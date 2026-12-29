import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const workflows = new URL('../../workflows/', import.meta.url);
const workflow = file => readFileSync(new URL(file, workflows), 'utf8');

const reviewStages = [
  'accessibility',
  'accessibility-triage',
  'architecture-design',
  'globalization',
  'localization',
  'performance',
  'security',
];

function assertReportOnly(text) {
  assert.doesNotMatch(text, /^\s*contents:\s*write\b/m);
  assert.doesNotMatch(text, /push[-_]to[-_]pull[-_]request[-_]branch|create[-_]pull[-_]request(?![-_]review)|\bgit\s+(?:commit|push|apply)\b/);
  for (const command of text.matchAll(/^.*--prompt-file .*$/gm)) {
    assert.doesNotMatch(command[0], /--allow-all-tools|--allow-all-paths|--allow-tool\s+['"\\]*(?:write\b|edit\b|shell\()/);
  }
}

for (const stage of reviewStages) {
  test(`hosted ${stage}: no repository mutations or generic agent editor in generated workflow`, () => {
    const lock = workflow(`ghaw-pr-${stage}.lock.yml`);
    assert.match(lock, /--prompt-file /);
    assertReportOnly(lock);
  });
}

for (const domain of ['accessibility', 'localization', 'performance', 'security']) {
  test(`${domain} controller has no repository mutation branch`, () => {
    assertReportOnly(workflow(`ghaw-pr-${domain}-controller.yml`));
  });
}

test('Localization keeps independent semantic review without handing it source-write tools', () => {
  const source = workflow('ghaw-pr-localization.md');
  assert.match(source, /name: localization-verification\r?\n[^\r\n]*\r?\ntools: \[view, grep, glob\]\r?\nstrict-tools-list: true/);
  assert.match(workflow('ghaw-pr-localization.lock.yml'), /needs\.detection\.outputs\.detection_success == 'true'/);
});

test('guard rejects permissions, direct and safe-output writes, and workspace editors', () => {
  for (const rejected of [
    '  contents: write',
    'push-to-pull-request-branch:',
    'git push origin HEAD',
    'git commit -m proposal',
    'git apply candidate.patch',
    'copilot --allow-all-tools --prompt-file prompt',
    'copilot --allow-tool write --prompt-file prompt',
    "copilot --allow-tool 'shell(git commit:*)' --prompt-file prompt",
    String.raw`copilot --allow-tool '\''shell(pwsh:*)'\'' --prompt-file prompt`,
  ]) {
    assert.throws(() => assertReportOnly(rejected), assert.AssertionError);
  }
  assertReportOnly('pull-requests: write\ncopilot --allow-tool safeoutputs --prompt-file prompt');
});
