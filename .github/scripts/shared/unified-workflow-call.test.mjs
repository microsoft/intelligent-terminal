import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

const workflows = new URL('../../workflows/', import.meta.url);
const domains = [
    'architecture-design',
    'globalization',
    'performance',
    'accessibility',
    'localization',
    'security',
];

for (const domain of domains) {
    test(`${domain} controller uses minimal workflow_call with explicit OTLP secrets and id-token: write`, () => {
        const controller = readFileSync(new URL(`ghaw-pr-${domain}-controller.yml`, workflows), 'utf8');
        assert.match(controller, new RegExp(`uses: \\./\\.github/workflows/ghaw-pr-${domain}\\.lock\\.yml`));
        assert.match(controller, /GH_AW_DEFAULT_OTLP_ENDPOINT:\s*\$\{\{\s*secrets\.GH_AW_DEFAULT_OTLP_ENDPOINT\s*\}\}/);
        assert.match(controller, /GH_AW_DEFAULT_OTLP_HEADERS:\s*\$\{\{\s*secrets\.GH_AW_DEFAULT_OTLP_HEADERS\s*\}\}/);
        assert.match(controller, /id-token:\s*write/);
        assert.doesNotMatch(controller, /createWorkflowDispatch|workflow_dispatch/);
    });

    test(`${domain} compiled lock uses gh-aw v1.4.8 native engine without mcp-scripts, issues: write, or implicit PR checkout`, () => {
        const lock = readFileSync(new URL(`ghaw-pr-${domain}.lock.yml`, workflows), 'utf8');
        assert.match(lock, /"compiler_version":"v1\.4\.8"/);
        assert.match(lock, /\n  workflow_call:/);
        assert.doesNotMatch(lock, /^\s*issues:\s*write\b/m);
        assert.doesNotMatch(lock, /mcpscripts|install_copilot_cli\.sh\s+1\.0\.90|security-review-driver\.mjs/);
        const agent = /\n  agent:\r?\n([\s\S]*?)(?=\r?\n  [\w-]+:\r?\n)/.exec(lock)?.[1];
        assert.ok(agent, `Missing agent job in ghaw-pr-${domain}.lock.yml`);
        if (domain !== 'architecture-design') {
            assert.doesNotMatch(agent, /name: Checkout PR branch|checkout_pr_branch\.cjs/);
        }
        assert.match(agent, /OTEL_EXPORTER_OTLP_HEADERS:/);
    });
}
