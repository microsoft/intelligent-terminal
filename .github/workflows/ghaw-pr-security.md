---
name: 'Intelligent Terminal Security Report Analysis'
description: 'Read-only same-repository security guidance backed by successful exact-head PR CI.'

on:
  workflow_dispatch:
    inputs:
      dispatch_id:
        description: 'Controller correlation identifier'
        required: true
        type: string
      pr_number:
        description: 'Pull request number'
        required: true
        type: string
      repo:
        description: 'Target owner/repository'
        required: true
        type: string
      expected_head_sha:
        description: 'Immutable pull request head'
        required: true
        type: string
      expected_base_sha:
        description: 'Observed pull request base tip'
        required: true
        type: string
      expected_workflow_sha:
        description: 'Controller-resolved trusted worker branch revision, independent of PR comparison base'
        required: true
        type: string
      ci_run_id:
        description: 'Verified successful exact-head PR build CI run'
        required: true
        type: string
      ci_run_attempt:
        description: 'Verified CI run attempt'
        required: true
        type: string
      comparison_base_sha:
        description: 'Controller-resolved merge base'
        required: true
        type: string
      head_ref:
        description: 'Pull request head branch'
        required: true
        type: string
      head_repo:
        description: 'Pull request head repository'
        required: true
        type: string

permissions:
  contents: read
  pull-requests: read
  actions: read
  copilot-requests: write

runtimes:
  node:
    version: '24'
    # Keep the existing setup action pin. The pinned compiler otherwise takes
    # its bundled pin before honoring action-version for the canonical spelling.
    action-repo: Actions/setup-node
    action-version: 8fccf151e3ba8038c300f83b40c8fd1e94f9c5ce # v7.2.0

env:
  GIT_NO_REPLACE_OBJECTS: '1'
  SECURITY_CI_RUN_ID: "${{ github.event.inputs.ci_run_id }}"
  SECURITY_CI_RUN_ATTEMPT: "${{ github.event.inputs.ci_run_attempt }}"

engine:
  id: copilot
  agent: security
  version: '1.0.90'
  env:
    SECURITY_CI_REQUIRED: 'true'
    SECURITY_CI_RUN_ID: "${{ github.event.inputs.ci_run_id }}"
    SECURITY_CI_RUN_ATTEMPT: "${{ github.event.inputs.ci_run_attempt }}"
    # Telemetry credentials remain available to native runner/gateway steps only.
    OTEL_EXPORTER_OTLP_HEADERS: "${{ '' }}"
    GH_AW_OTLP_ENDPOINTS: "${{ '' }}"
    GH_AW_OTLP_ALL_HEADERS: "${{ '' }}"
  command: 'exec node "${RUNNER_TEMP}/gh-aw/security-review-native/security-review-driver.mjs" "${RUNNER_TEMP}/gh-aw/bin/copilot"'
  harness:
    max-retries: 0
    watchdog-timeout: 600
imports:
  - .github/agents/security.agent.md
  - shared/ghaw-pr-security-tools.md
  - shared/review-evidence.md

skills:
  - .github/skills/pr-security

checkout:
  ref: ${{ github.workflow_sha }}
  fetch-depth: 0

tools:
  github: false
  bash: []
  cli-proxy: false
  edit: false

sandbox:
  mcp:
    env:
      MCP_GATEWAY_LOG_DIR: /tmp/gh-aw-security-private/mcp-gateway
      GH_AW_MCP_LOG_DIR: ${{ runner.temp }}/gh-aw/safeoutputs/private-security-logs

jobs:
  prepare:
    runs-on: ubuntu-latest
    timeout-minutes: 5
    permissions:
      contents: read
      pull-requests: read
      actions: read
    outputs:
      trusted_code_revision: ${{ steps.validate.outputs.trusted_code_revision }}
    steps:
      - name: Checkout trusted admission code
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          ref: ${{ github.workflow_sha }}
          persist-credentials: false
      - name: Validate immutable dispatch
        id: validate
        shell: bash
        env:
          PR_NUMBER: ${{ github.event.inputs.pr_number }}
          EXPECTED_HEAD_SHA: ${{ github.event.inputs.expected_head_sha }}
          EXPECTED_BASE_SHA: ${{ github.event.inputs.expected_base_sha }}
          COMPARISON_BASE_SHA: ${{ github.event.inputs.comparison_base_sha }}
          HEAD_REPO: ${{ github.event.inputs.head_repo }}
          TARGET_REPOSITORY: ${{ github.event.inputs.repo }}
          REPOSITORY: ${{ github.repository }}
          TRUSTED_WORKFLOW_SHA: ${{ github.workflow_sha }}
          EXPECTED_WORKFLOW_SHA: ${{ github.event.inputs.expected_workflow_sha }}
          CI_RUN_ID: ${{ github.event.inputs.ci_run_id }}
          CI_RUN_ATTEMPT: ${{ github.event.inputs.ci_run_attempt }}
          HEAD_REF: ${{ github.event.inputs.head_ref }}
          GH_TOKEN: ${{ github.token }}
        run: |
          set -euo pipefail
          [[ "$PR_NUMBER" =~ ^[1-9][0-9]*$ ]]
          [[ "$EXPECTED_HEAD_SHA" =~ ^[0-9a-f]{40}$ ]]
          [[ "$EXPECTED_BASE_SHA" =~ ^[0-9a-f]{40}$ ]]
          [[ "$COMPARISON_BASE_SHA" =~ ^[0-9a-f]{40}$ ]]
          [ "$GITHUB_RUN_ATTEMPT" = 1 ]
          [[ "$EXPECTED_WORKFLOW_SHA" =~ ^[0-9a-f]{40}$ ]]
          [ "$TRUSTED_WORKFLOW_SHA" = "$EXPECTED_WORKFLOW_SHA" ]
          [ "$TARGET_REPOSITORY" = "$REPOSITORY" ]
          [ "$HEAD_REPO" = "$REPOSITORY" ]
          current_head="$(gh api "/repos/$REPOSITORY/pulls/$PR_NUMBER" --jq .head.sha)"
          current_head_repo="$(gh api "/repos/$REPOSITORY/pulls/$PR_NUMBER" --jq .head.repo.full_name)"
          [ "$current_head" = "$EXPECTED_HEAD_SHA" ]
          [ "$current_head_repo" = "$HEAD_REPO" ]
          node --input-type=module <<'NODE'
          import { verifyCiSecurity } from './.github/skills/pr-security/scripts/security-review.mjs';
          verifyCiSecurity();
          NODE
          echo "trusted_code_revision=$TRUSTED_WORKFLOW_SHA" >> "$GITHUB_OUTPUT"

  agent:
    needs: [prepare]
    timeout-minutes: 60

  finalize:
    needs: [agent]
    runs-on: ubuntu-latest
    timeout-minutes: 10
    permissions:
      contents: read
      pull-requests: read
      actions: read
    steps:
      - name: Checkout trusted report validation code
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          ref: ${{ github.workflow_sha }}
          persist-credentials: false
      - name: Download completed guidance handoff
        uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with:
          name: ghaw-pr-security-guidance-${{ github.event.inputs.pr_number }}-${{ github.event.inputs.expected_head_sha }}
          path: ${{ runner.temp }}/security-final
      - name: Verify the guidance still describes the current PR head
        shell: bash
        env:
          GH_TOKEN: ${{ github.token }}
          REPOSITORY: ${{ github.repository }}
          PR_NUMBER: ${{ github.event.inputs.pr_number }}
          EXPECTED_BASE_SHA: ${{ github.event.inputs.expected_base_sha }}
          EXPECTED_HEAD_SHA: ${{ github.event.inputs.expected_head_sha }}
        run: |
          set -euo pipefail
          live="$(gh api "/repos/$REPOSITORY/pulls/$PR_NUMBER")"
          jq -e --arg head "$EXPECTED_HEAD_SHA" --arg base "$EXPECTED_BASE_SHA" --arg repo "$REPOSITORY" \
            '.state == "open" and .head.sha == $head and .base.sha == $base and .head.repo.full_name == $repo' \
            <<< "$live" > /dev/null
          printf '## Security · Review\n\n**Draft only — detection and publication are pending.**\n\n' >> "$GITHUB_STEP_SUMMARY"
          cat "$RUNNER_TEMP/security-final/security-summary.md" >> "$GITHUB_STEP_SUMMARY"
      - name: Upload final trusted security artifact
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with:
          name: ghaw-pr-security-${{ github.event.inputs.pr_number }}-${{ github.event.inputs.expected_head_sha }}
          path: |
            ${{ runner.temp }}/security-final/security-scope.validated.json
            ${{ runner.temp }}/security-final/security-findings.validated.json
            ${{ runner.temp }}/security-final/security-summary.md
            ${{ runner.temp }}/security-final/security-status.txt
            ${{ runner.temp }}/security-final/security-ci-warning-dispositions.json
          if-no-files-found: error
          retention-days: 30

  detection:
    needs: [finalize]
    pre-steps:
      - name: Checkout trusted detector binding code
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          ref: ${{ github.workflow_sha }}
          persist-credentials: false
      - name: Download finalized detector inputs
        uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with:
          name: ghaw-pr-security-${{ github.event.inputs.pr_number }}-${{ github.event.inputs.expected_head_sha }}
          path: ${{ runner.temp }}/security-payload
      - name: Install trusted exact-input detector binding
        shell: bash
        env:
          TRUSTED_SHA: ${{ github.workflow_sha }}
          EXPECTED_WORKFLOW_SHA: ${{ github.event.inputs.expected_workflow_sha }}
          EXPECTED_BASE_SHA: ${{ github.event.inputs.expected_base_sha }}
          EXPECTED_HEAD_SHA: ${{ github.event.inputs.expected_head_sha }}
          COMPARISON_BASE_SHA: ${{ github.event.inputs.comparison_base_sha }}
          PR_NUMBER: ${{ github.event.inputs.pr_number }}
          SECURITY_SCOPE_FILE: security-scope.validated.json
        run: |
          set -euo pipefail
          node .github/scripts/ghaw-pr-security/security-detector.mjs prepare
          for key in TRUSTED_SHA EXPECTED_WORKFLOW_SHA EXPECTED_BASE_SHA EXPECTED_HEAD_SHA COMPARISON_BASE_SHA PR_NUMBER SECURITY_SCOPE_FILE; do
            printf '%s=%s\n' "$key" "${!key}" >> "$GITHUB_ENV"
          done

  publication_gate:
    needs: [agent, detection, finalize]
    runs-on: ubuntu-latest
    timeout-minutes: 5
    permissions:
      contents: read
      actions: read
    steps:
      - name: Checkout trusted detector attestation code
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          ref: ${{ github.workflow_sha }}
          persist-credentials: false
      - name: Download final security payload
        uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with:
          name: ghaw-pr-security-${{ github.event.inputs.pr_number }}-${{ github.event.inputs.expected_head_sha }}
          path: ${{ runner.temp }}/security-payload
      - name: Download trusted host detector completion
        uses: actions/download-artifact@9000827ccba6bdab643e8b6fd33ac0654aef8333 # v8.0.2
        with:
          name: ghaw-pr-security-detector-host-${{ github.run_id }}-${{ github.run_attempt }}-${{ github.event.inputs.pr_number }}
          path: ${{ runner.temp }}/security-detection
      - name: Attest successful generated detector outcome
        shell: bash
        env:
          DETECTION_SUCCESS: ${{ needs.detection.outputs.detection_success }}
          DETECTION_CONCLUSION: ${{ needs.detection.outputs.detection_conclusion }}
          GH_TOKEN: ${{ github.token }}
          TRUSTED_SHA: ${{ github.workflow_sha }}
          EXPECTED_WORKFLOW_SHA: ${{ github.event.inputs.expected_workflow_sha }}
          EXPECTED_BASE_SHA: ${{ github.event.inputs.expected_base_sha }}
          EXPECTED_HEAD_SHA: ${{ github.event.inputs.expected_head_sha }}
          COMPARISON_BASE_SHA: ${{ github.event.inputs.comparison_base_sha }}
          PR_NUMBER: ${{ github.event.inputs.pr_number }}
        run: |
          set -euo pipefail
          node .github/skills/pr-security/scripts/security-review.mjs attest-detector \
            --scope "$RUNNER_TEMP/security-payload/security-scope.validated.json" \
            --report "$RUNNER_TEMP/security-payload/security-findings.validated.json" \
            --host-completion "$RUNNER_TEMP/security-detection/security-detector-host.json" \
            --output "$RUNNER_TEMP/security-detector-proof.json"
      - name: Upload trusted detector publication proof
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with:
          name: ghaw-pr-security-detector-proof-${{ github.run_id }}-${{ github.run_attempt }}-${{ github.event.inputs.pr_number }}
          path: ${{ runner.temp }}/security-detector-proof.json
          if-no-files-found: error
          retention-days: 14

safe-outputs:
  github-token: ${{ secrets.GITHUB_TOKEN }}
  staged: true
  threat-detection:
    post-steps:
      - name: Conclude detector for publication
        id: security_detector_conclusion
        shell: bash
        env:
          DETECTION_EXECUTION_OUTCOME: ${{ steps.detection_agentic_execution.outcome }}
        run: |
          set -euo pipefail
          node "$RUNNER_TEMP/gh-aw/security-detector-native/security-detector.mjs" host-conclude
      - name: Attest original detector outcomes on host
        id: security_detector_host_completion
        shell: bash
        env:
          DETECTION_EXECUTION_OUTCOME: ${{ steps.detection_agentic_execution.outcome }}
          DETECTION_CONCLUSION_OUTCOME: ${{ steps.security_detector_conclusion.outcome }}
        run: |
          set -euo pipefail
          node "$RUNNER_TEMP/gh-aw/security-detector-native/security-detector.mjs" host-complete
      - name: Upload trusted host detector completion
        if: steps.security_detector_host_completion.outcome == 'success'
        uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
        with:
          name: ghaw-pr-security-detector-host-${{ github.run_id }}-${{ github.run_attempt }}-${{ github.event.inputs.pr_number }}
          path: ${{ runner.temp }}/security-detector-host/security-detector-host.json
          if-no-files-found: error
          retention-days: 14
  report-failure-as-issue: false
  report-failed-jobs: false
  create-check-run:
    max: 1
    staged: true
  missing-data:
    create-issue: false
  missing-tool:
    create-issue: false
  noop:
    report-as-issue: false
  report-incomplete:
    create-issue: false

steps:
  - name: Install pinned CLI for the trusted security driver
    shell: bash
    env:
      GH_HOST: github.com
    run: |
      set -euo pipefail
      bash "${RUNNER_TEMP}/gh-aw/actions/install_copilot_cli.sh" 1.0.90
      binary="$(command -v copilot)"
      [ -x "$binary" ]
      mkdir -p "$RUNNER_TEMP/gh-aw/bin"
      cp "$binary" "$RUNNER_TEMP/gh-aw/bin/copilot"
      chmod 755 "$RUNNER_TEMP/gh-aw/bin/copilot"

  - name: Install symlink-safe trusted guidance restoration
    shell: bash
    env:
      TRUSTED_SHA: ${{ github.workflow_sha }}
    run: |
      set -euo pipefail
      restore="$RUNNER_TEMP/gh-aw/restore-security-review-trusted-inputs.mjs"
      git -c core.fsmonitor=false show "$TRUSTED_SHA:.github/scripts/ghaw-pr-security/restore-security-review-trusted-inputs.mjs" > "$restore"
      node "$restore" install --workspace "$GITHUB_WORKSPACE" --trusted-sha "$TRUSTED_SHA" --actions-dir "$RUNNER_TEMP/gh-aw/actions"
      bash "${RUNNER_TEMP}/gh-aw/actions/restore_base_github_folders.sh"

  - name: Prepare immutable guidance scope
    shell: bash
    env:
      EXPECTED_BASE_SHA: ${{ github.event.inputs.expected_base_sha }}
      EXPECTED_HEAD_SHA: ${{ github.event.inputs.expected_head_sha }}
      COMPARISON_BASE_SHA: ${{ github.event.inputs.comparison_base_sha }}
      PR_NUMBER: ${{ github.event.inputs.pr_number }}
      TRUSTED_SHA: ${{ github.workflow_sha }}
      EXPECTED_WORKFLOW_SHA: ${{ github.event.inputs.expected_workflow_sha }}
      CI_RUN_ID: ${{ github.event.inputs.ci_run_id }}
      CI_RUN_ATTEMPT: ${{ github.event.inputs.ci_run_attempt }}
      HEAD_REF: ${{ github.event.inputs.head_ref }}
      GH_TOKEN: ${{ github.token }}
    run: |
      set -euo pipefail
      mkdir -p /tmp/gh-aw/agent
      rm -f /tmp/gh-aw/security-scope.json /tmp/gh-aw/agent/security-findings.json
      rm -f /tmp/gh-aw/agent/security-driver-completion.json
      trusted_validator="$RUNNER_TEMP/security-review.mjs"
      git show "$TRUSTED_SHA:.github/skills/pr-security/scripts/security-review.mjs" > "$trusted_validator"
      cp "$trusted_validator" "$RUNNER_TEMP/gh-aw/security-review-check.mjs"
      cp "$trusted_validator" "$RUNNER_TEMP/gh-aw/security-review.mjs"
      [ "$TRUSTED_SHA" = "$EXPECTED_WORKFLOW_SHA" ]
      [ "$GITHUB_RUN_ATTEMPT" = 1 ]
      [[ "$EXPECTED_HEAD_SHA" =~ ^[0-9a-f]{40}$ ]]
      [[ "$EXPECTED_BASE_SHA" =~ ^[0-9a-f]{40}$ ]]
      git -c credential.helper= -c 'credential.helper=!gh auth git-credential' \
        fetch --no-tags origin "$EXPECTED_BASE_SHA" "$EXPECTED_HEAD_SHA"
      git show "$TRUSTED_SHA:.github/skills/pr-security/scripts/ci-security.mjs" > "$RUNNER_TEMP/gh-aw/ci-security.mjs"
      git show "$TRUSTED_SHA:build/scripts/ci-security-analysis.mjs" > "$RUNNER_TEMP/gh-aw/ci-analysis-contract.mjs"
      node --input-type=module - "$trusted_validator" <<'NODE'
      import { execFileSync } from 'node:child_process';
      import { mkdirSync, writeFileSync, readdirSync, lstatSync } from 'node:fs';
      import { join } from 'node:path';
      import { pathToFileURL } from 'node:url';
      const { verifyCiSecurity } = await import(pathToFileURL(process.argv[2]));
      const verified = verifyCiSecurity();
      const root = join(process.env.RUNNER_TEMP, 'gh-aw', 'ci-security');
      mkdirSync(root, { mode: 0o700 });
      for (const artifact of verified.artifacts) {
        const directory = join(root, artifact.language);
        mkdirSync(directory, { mode: 0o700 });
        execFileSync('gh', ['run', 'download', verified.identity.runId, '--repo',
          process.env.GITHUB_REPOSITORY, '--name', artifact.name, '--dir', directory], { stdio: 'pipe' });
        const names = readdirSync(directory);
        const stat = lstatSync(join(directory, 'findings.json'));
        if (names.length !== 1 || names[0] !== 'findings.json' || !stat.isFile() ||
            stat.isSymbolicLink() || stat.size > 2 * 1024 * 1024) throw Error('Invalid CI findings artifact layout.');
      }
      const confirmed = verifyCiSecurity();
      if (JSON.stringify(confirmed.identity) !== JSON.stringify(verified.identity) ||
          JSON.stringify(confirmed.artifacts) !== JSON.stringify(verified.artifacts)) {
        throw Error('CI identity changed during artifact download.');
      }
      writeFileSync(join(root, 'identity.json'), JSON.stringify(verified.identity), { flag: 'wx', mode: 0o600 });
      NODE
      driver_dir="$RUNNER_TEMP/gh-aw/security-review-native"
      mkdir -p "$driver_dir"
      cp "$trusted_validator" "$driver_dir/security-review.mjs"
      cp "$RUNNER_TEMP/gh-aw/ci-security.mjs" "$driver_dir/ci-security.mjs"
      cp "$RUNNER_TEMP/gh-aw/ci-analysis-contract.mjs" "$driver_dir/ci-analysis-contract.mjs"
      git show "$TRUSTED_SHA:.github/scripts/ghaw-pr-security/security-review-driver.mjs" > "$driver_dir/security-review-driver.mjs"
      git show "$TRUSTED_SHA:.github/scripts/ghaw-pr-security/prepare-security-review-private-logs.mjs" > "$driver_dir/prepare-security-review-private-logs.mjs"
      node "$trusted_validator" scope \
        --base "$EXPECTED_BASE_SHA" \
        --head "$EXPECTED_HEAD_SHA" \
        --pr "$PR_NUMBER" \
        --relation same-repo \
        --mode guide \
        --output /tmp/gh-aw/security-scope.json
      [ "$(node -p "JSON.parse(require('fs').readFileSync('/tmp/gh-aw/security-scope.json','utf8')).baseSha")" = "$COMPARISON_BASE_SHA" ]
      cp /tmp/gh-aw/security-scope.json "$RUNNER_TEMP/gh-aw/security-report-scope.json"
      node "$trusted_validator" init-report \
        --scope /tmp/gh-aw/security-scope.json \
        --output /tmp/gh-aw/agent/security-findings.json

pre-agent-steps:
  - name: Prepare private security review log sinks before native services
    shell: bash
    run: |
      set -euo pipefail
      node "$RUNNER_TEMP/gh-aw/security-review-native/prepare-security-review-private-logs.mjs" \
        --actions-dir "$RUNNER_TEMP/gh-aw/actions" \
        --private-root /tmp/gh-aw-security-private \
        --collected-root /tmp/gh-aw \
        --safe-outputs-root "$RUNNER_TEMP/gh-aw/safeoutputs" \
        --workspace "$GITHUB_WORKSPACE"
  - name: Restore immutable skill bytes after generated skill installation
    shell: bash
    env:
      TRUSTED_SHA: ${{ github.workflow_sha }}
    run: |
      set -euo pipefail
      node "$RUNNER_TEMP/gh-aw/restore-security-review-trusted-inputs.mjs" restore \
        --workspace "$GITHUB_WORKSPACE" --trusted-sha "$TRUSTED_SHA" --only skill
  - name: Bind hosted Security tools after generated agent restoration
    shell: bash
    env:
      TRUSTED_SHA: ${{ github.workflow_sha }}
    run: |
      set -euo pipefail
      node "$RUNNER_TEMP/gh-aw/restore-security-review-trusted-inputs.mjs" restore \
        --workspace "$GITHUB_WORKSPACE" --trusted-sha "$TRUSTED_SHA" --only hosted-profile
  - name: Enforce credential-free agent checkout
    shell: bash
    run: |
      set -euo pipefail
      bash "${RUNNER_TEMP}/gh-aw/actions/clean_git_credentials.sh"
      node "$RUNNER_TEMP/gh-aw/security-review-check.mjs" verify-credentials --workspace "$GITHUB_WORKSPACE"
  - name: Revalidate successful exact-head CI immediately before inference
    shell: bash
    env:
      GH_TOKEN: ${{ github.token }}
      CI_RUN_ID: ${{ github.event.inputs.ci_run_id }}
      CI_RUN_ATTEMPT: ${{ github.event.inputs.ci_run_attempt }}
      EXPECTED_HEAD_SHA: ${{ github.event.inputs.expected_head_sha }}
      EXPECTED_BASE_SHA: ${{ github.event.inputs.expected_base_sha }}
      EXPECTED_WORKFLOW_SHA: ${{ github.event.inputs.expected_workflow_sha }}
      HEAD_REF: ${{ github.event.inputs.head_ref }}
      PR_NUMBER: ${{ github.event.inputs.pr_number }}
    run: |
      set -euo pipefail
      [ "$GITHUB_RUN_ATTEMPT" = 1 ]
      node --input-type=module - "$RUNNER_TEMP/gh-aw/security-review-check.mjs" <<'NODE'
      import { readFileSync } from 'node:fs';
      import { pathToFileURL } from 'node:url';
      const { verifyCiSecurity } = await import(pathToFileURL(process.argv[2]));
      const actual = verifyCiSecurity().identity;
      const protectedIdentity = JSON.parse(readFileSync(`${process.env.RUNNER_TEMP}/gh-aw/ci-security/identity.json`, 'utf8'));
      if (JSON.stringify(actual) !== JSON.stringify(protectedIdentity)) throw Error('CI identity changed before inference.');
      NODE

post-steps:
  - name: Validate exact-head report and driver completion
    shell: bash
    env:
      EXPECTED_BASE_SHA: ${{ github.event.inputs.expected_base_sha }}
      EXPECTED_HEAD_SHA: ${{ github.event.inputs.expected_head_sha }}
      COMPARISON_BASE_SHA: ${{ github.event.inputs.comparison_base_sha }}
      PR_NUMBER: ${{ github.event.inputs.pr_number }}
      CI_RUN_ID: ${{ github.event.inputs.ci_run_id }}
      CI_RUN_ATTEMPT: ${{ github.event.inputs.ci_run_attempt }}
    run: |
      set -euo pipefail
      output="$RUNNER_TEMP/security-guidance"
      mkdir "$output"
      node .github/scripts/ghaw-pr-security/hosted-security-report.mjs finalize \
        "$RUNNER_TEMP/gh-aw/security-report-scope.json" /tmp/gh-aw/agent/security-findings.json \
        /tmp/gh-aw/agent/security-ci-warning-dispositions.json /tmp/gh-aw/agent/security-driver-completion.json \
        /tmp/gh-aw/agent_output.json "$output"

  - name: Upload completed guidance handoff
    uses: actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9 # v7.0.2
    with:
      name: ghaw-pr-security-guidance-${{ github.event.inputs.pr_number }}-${{ github.event.inputs.expected_head_sha }}
      path: ${{ runner.temp }}/security-guidance
      if-no-files-found: error
      retention-days: 30

timeout-minutes: 45
max-ai-credits: 800
max-daily-ai-credits: 5000

concurrency:
  group: 'PR CI-${{ github.event.inputs.pr_number }}'
  job-discriminator: ${{ github.run_id }}
  cancel-in-progress: false
  queue: max

# Retain the run-title prefix used by the shared publication provenance validator.
run-name: 'Security Repair ${{ github.event.inputs.dispatch_id }}'
---

Read-only same-repository security review for PR
#${{ github.event.inputs.pr_number }}.

Read `/tmp/gh-aw/security-scope.json`, then follow
`.github/skills/pr-security/SKILL.md` in `guide` mode against comparison
base `${{ github.event.inputs.comparison_base_sha }}` and immutable head
`${{ github.event.inputs.expected_head_sha }}`.

Use the full PR comparison, not a prior review's head-to-head delta. The
native completion proof requires all PR hunks, and the CI
warning dispositions must cover the exact admitted CI run and attempt.

The skill is authoritative for review coverage, evidence, severity, privacy,
and report presentation. Inspect every changed hunk and follow each applicable
trust boundary. Read PR source through the immutable native tools, not from
the trusted workflow checkout. Report actionable guidance and validation
plans without editing source or producing a patch.

Follow its CI warning proposal procedure as well: read the matching CI
warnings, record a fix-or-ignore proposal for each, and include priority,
PR relevance and an owner/coding-agent handoff in your summary. Do not apply
or suppress those proposals automatically.

Use the prepared `/tmp/gh-aw/agent/security-findings.json` identity and submit
the completed JSON plus agent-authored Markdown through
`submit-security-report`, as separate `report_json` and `summary_markdown`
strings. Do not include `summaryMarkdown` in the submitted JSON; the tool
stores the accepted Markdown there. Submit the template body only: the
controller adds the SHA-labelled wrapper. The
visible scope is advisory; the tool validates
against protected native scope before writing the fixed report destination.
Do not write the report directly or overwrite `/tmp/gh-aw/agent_output.json`.
Follow the skill's guidance template and field limits; omit commit
placeholders. Correct rejected submissions through that same tool. Emit
exactly one terminal `noop` after acceptance. Never execute PR code, delegate,
or post directly to the PR. The trusted controller owns publication;
remediation and build/test validation remain with the PR owner.
