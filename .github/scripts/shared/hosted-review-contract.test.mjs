import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const workflows = new URL('../../workflows/', import.meta.url);
const workflow = file => readFileSync(new URL(file, workflows), 'utf8');

const reviewStages = [
  'accessibility',
  'architecture-design',
  'globalization',
  'localization',
  'performance',
  'security',
];
const skills = {
  accessibility: 'accessibility-review',
  'architecture-design': 'architecture-design-review',
  globalization: 'functional-globalization-review',
  localization: 'ensure-localization',
  performance: 'performance-review',
  security: 'pr-security',
};
const standaloneTools = {
  accessibility: undefined, // Deliberately retain caller-scoped standalone capabilities.
  'architecture-design': "tools: ['read', 'search', 'execute']",
  globalization: "tools: ['read', 'search', 'execute']",
  localization: "tools: ['read', 'edit', 'search', 'execute', 'agent']",
  performance: "tools: ['read', 'edit', 'search', 'execute']",
  security: 'tools:\n  - read\n  - skill',
};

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

  test(`hosted ${stage}: reusable profile and skill are bound without changing standalone grants`, () => {
    const rolePath = `.github/agents/${stage}.agent.md`;
    const skillPath = `.github/skills/${skills[stage]}/SKILL.md`;
    const profile = readFileSync(new URL(`../../../${rolePath}`, import.meta.url), 'utf8').replace(/\r\n/g, '\n');
    const source = workflow(`ghaw-pr-${stage}.md`);
    const lock = workflow(`ghaw-pr-${stage}.lock.yml`);
    const [, metadata, body] = /^---\n([\s\S]*?)\n---\n([\s\S]*)$/.exec(profile);
    const description = /^description: '(.+)'$/m.exec(metadata)?.[1];
    assert.ok(description && description.length >= 50 && description.length <= 150);
    assert.doesNotMatch(metadata, /^(?:model|target):/m);
    assert.equal(/^tools:[^\n]*(?:\n  - [^\n]*)*/m.exec(metadata)?.[0], standaloneTools[stage]);
    assert.deepEqual([...body.matchAll(/^## (.+)$/gm)].map(match => match[1]), [
      'Identity and Role', 'Core Responsibilities', 'Approach and Methodology',
      'Guidelines and Constraints', 'Output Expectations',
    ]);
    assert.ok(body.includes(`${skills[stage]}/SKILL.md`));
    assert.ok(body.length < 30_000);
    const skill = readFileSync(new URL(`../../../${skillPath}`, import.meta.url), 'utf8');
    assert.ok(skill.length);
    for (const portable of [body, skill]) {
      assert.doesNotMatch(portable, /\/tmp\/gh-aw|RUNNER_TEMP|GITHUB_WORKSPACE|safeoutputs\/|mcpscripts\/|\.github\/workflows\//);
    }

    if (stage === 'localization') {
      // Import as text on the read-only mount, not as a callable repair profile.
      assert.match(source, /git show "\$WORKFLOW_SHA:\.github\/agents\/localization\.agent\.md" > "\$evidence\/ROLE\.md"/);
      assert.match(source, /\/tmp\/gh-aw\/localization-review\/ROLE\.md/);
      assert.ok(lock.includes('WORKFLOW_SHA:.github/agents/localization.agent.md'));
      assert.doesNotMatch(lock, /GH_AW_AGENT_FILE: .*localization\.agent\.md/);
      assert.match(lock, /localization-review:ro/);
    } else {
      assert.ok(source.includes(`  - ${rolePath}`));
      assert.ok(lock.includes(`{{#runtime-import ${rolePath}}}`));
      assert.ok(lock.includes(`GH_AW_AGENT_FILE: "${rolePath}"`));
    }

    if (['accessibility', 'localization', 'performance'].includes(stage)) {
      assert.ok(source.includes(`:${skillPath}"`), 'the workflow reads the trusted skill blob');
      assert.ok(lock.includes(`:${skillPath}`));
    } else {
      assert.ok(source.includes(`  - .github/skills/${skills[stage]}`));
      assert.ok(lock.includes(`".github/skills/${skills[stage]}"`));
    }
    assert.match(source, /github\.workflow_sha/);
  });
}

for (const domain of ['accessibility', 'localization', 'performance', 'security']) {
  test(`${domain} controller has no repository mutation branch`, () => {
    assertReportOnly(workflow(`ghaw-pr-${domain}-controller.yml`));
  });
}

test('Localization keeps detector-gated report-only review without a nested specialist', () => {
  const source = workflow('ghaw-pr-localization.md');
  assert.doesNotMatch(source, /^## agent:/m);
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
