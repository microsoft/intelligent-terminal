// Hermetic producer probe, not a model-quality test. The actual released CLI
// talks only to a scripted localhost OpenAI provider and this stdio MCP server.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { readFileSync, mkdirSync } from 'node:fs';
import { resolve } from 'node:path';
import { pathToFileURL, fileURLToPath } from 'node:url';
import { createInterface } from 'node:readline';
import { readSecurityDiff, readSecurityDiffPage } from './security-review.mjs';

if (process.argv[2] === 'mcp') {
  const { wrapMCPContent } = await import(pathToFileURL(process.env.SECURITY_GHAW_PROCESS_MODULE).href);
  const scope = JSON.parse(readFileSync(process.env.SECURITY_FIXTURE_SCOPE, 'utf8'));
  for await (const line of createInterface({ input: process.stdin })) {
    const request = JSON.parse(line);
    if (request.id === undefined) continue;
    let result;
    if (request.method === 'initialize') {
      result = { protocolVersion: request.params.protocolVersion,
        capabilities: { tools: {} }, serverInfo: { name: 'security-contract-test', version: '1' } };
    } else if (request.method === 'tools/list') {
      result = { tools: [{ name: 'read_security_diff', description: 'Read an immutable diff page',
        inputSchema: { type: 'object', properties: {
          paths_json: { type: 'string', default: '[]' }, offset: { type: 'integer', default: 0 },
        } } }] };
    } else if (request.method === 'tools/call') {
      assert.equal(request.params.name, 'read_security_diff');
      const { paths_json = '[]', offset = 0 } = request.params.arguments;
      const value = process.env.SECURITY_FIXTURE_MODE === 'unpaged'
        ? { baseSha: scope.baseSha, headSha: scope.headSha,
          diff: readSecurityDiff(scope, JSON.parse(paths_json), process.env.SECURITY_FIXTURE_WORKSPACE) }
        : readSecurityDiffPage(scope, JSON.parse(paths_json), offset, process.env.SECURITY_FIXTURE_WORKSPACE);
      // Execute the pinned gh-aw implementation, not a copied/guessed wrapper.
      result = { ...wrapMCPContent(value), isError: false };
    } else result = {};
    process.stdout.write(`${JSON.stringify({ jsonrpc: '2.0', id: request.id, result })}\n`);
  }
}

export async function captureDiffProducer({ runtime, wrapper, root, workspace, scopePath, mode }) {
  const home = resolve(root, `home-${mode}`);
  mkdirSync(home);
  let calls = 0;
  const receivedPages = [];
  let providerError;
  const server = createServer(async (req, res) => {
    try {
      assert.equal(req.url, '/v1/chat/completions');
      let raw = '';
      for await (const part of req) raw += part;
      const body = JSON.parse(raw);
      const name = body.tools?.find(tool => tool.function?.name === 'mcpscripts-read_security_diff')?.function.name;
      assert(name, 'the provider must receive the real registered MCP tool');
      const previous = body.messages.filter(message => message.role === 'tool').at(-1);
      let offset = 0;
      let done = false;
      if (previous) {
        assert.equal(typeof previous.content, 'string');
        if (mode === 'unpaged') {
          done = true;
        } else {
          const page = JSON.parse(previous.content);
          receivedPages.push(page);
          offset = page.nextOffset;
          done = offset === null;
        }
      }
      assert(calls < 100, 'bounded fixture tool loop');
      const delta = done ? { role: 'assistant', content: 'Contract probe complete.' }
        : { role: 'assistant', tool_calls: [{ index: 0, id: `native-page-${calls++}`, type: 'function',
          function: { name, arguments: JSON.stringify({ paths_json: '[]', offset }) } }] };
      assert.equal(body.stream, true);
      res.writeHead(200, { 'content-type': 'text/event-stream' });
      const envelope = { id: 'local-contract-probe', object: 'chat.completion.chunk',
        created: 0, model: 'security-contract-fixture' };
      res.write(`data: ${JSON.stringify({ ...envelope, choices: [{ index: 0, delta, finish_reason: null }] })}\n\n`);
      res.write(`data: ${JSON.stringify({ ...envelope,
        choices: [{ index: 0, delta: {}, finish_reason: done ? 'stop' : 'tool_calls' }],
        usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 } })}\n\n`);
      res.end('data: [DONE]\n\n');
    } catch (error) {
      providerError = error;
      res.writeHead(400); res.end('Invalid contract probe request');
    }
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  // Whitelist environment: never forward the developer's credentials, auth
  // stores, provider settings, proxies or MCP configuration into the probe.
  const env = Object.fromEntries(['PATH', 'Path', 'SystemRoot', 'WINDIR', 'TEMP', 'TMP',
    'PATHEXT', 'ComSpec'].filter(key => process.env[key]).map(key => [key, process.env[key]]));
  Object.assign(env, {
    HOME: home, USERPROFILE: home, COPILOT_HOME: home,
    XDG_CONFIG_HOME: home, XDG_STATE_HOME: home, GH_CONFIG_DIR: home,
    COPILOT_PROVIDER_BASE_URL: `http://127.0.0.1:${server.address().port}/v1`,
    COPILOT_PROVIDER_TYPE: 'openai', COPILOT_PROVIDER_WIRE_API: 'completions',
    COPILOT_MODEL: 'security-contract-fixture', COPILOT_AUTO_UPDATE: 'false',
    DO_NOT_TRACK: '1', NO_PROXY: '127.0.0.1,localhost', no_proxy: '127.0.0.1,localhost',
    SECURITY_GHAW_PROCESS_MODULE: wrapper, SECURITY_FIXTURE_SCOPE: scopePath,
    SECURITY_FIXTURE_WORKSPACE: workspace, SECURITY_FIXTURE_MODE: mode,
  });
  const mcp = { mcpServers: { mcpscripts: { type: 'stdio', command: process.execPath,
    args: [fileURLToPath(import.meta.url), 'mcp'], tools: ['*'] } } };
  const args = [resolve(runtime, 'index.js'), '--no-auto-update', '--prefer-version', '1.0.90',
    '--disable-builtin-mcps', '--available-tools', 'mcpscripts-read_security_diff',
    '--allow-tool', 'mcpscripts', '--deny-tool', 'shell', '--deny-tool', 'write',
    '--additional-mcp-config', JSON.stringify(mcp), '--output-format', 'json',
    '--log-dir', resolve(root, `logs-${mode}`), '--log-level', 'all',
    '--prompt', 'Read all immutable diff pages with paths_json [] and follow nextOffset until null.'];
  let stdout = '', stderr = '';
  const child = spawn(process.execPath, args, { cwd: home, env, stdio: ['ignore', 'pipe', 'pipe'] });
  child.stdout.on('data', chunk => stdout += chunk);
  child.stderr.on('data', chunk => stderr += chunk);
  const timer = setTimeout(() => child.kill(), 60_000);
  try {
    const code = await new Promise((resolve, reject) => {
      child.once('error', reject); child.once('exit', resolve);
    });
    if (providerError) throw providerError;
    assert.equal(code, 0, stderr);
    assert(stdout.length < 2 * 1024 * 1024, 'bounded producer capture');
    return { stdout, receivedPages };
  } finally {
    clearTimeout(timer);
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  }
}
