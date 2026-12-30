---
mcp-scripts:
  # gh-aw accepts number inputs here; the trusted readers still enforce integer bounds.
  read-ci-security-findings:
    description: 'Read one bounded page of matching-CI high/medium warnings. Changed-line flags do not establish whether a warning is related to the PR.'
    inputs:
      offset:
        type: number
        default: 0
        description: 'Nonnegative integer offset returned by the preceding page.'
      limit:
        type: number
        default: 20
        description: 'Integer page size from 1 to 20.'
    env:
      SECURITY_NATIVE_DIR: ${{ runner.temp }}/gh-aw
      SECURITY_REVIEW_RUN_URL: ${{ github.server_url }}/${{ github.repository }}/actions/runs/${{ github.run_id }}
      SECURITY_REPOSITORY_URL: ${{ github.server_url }}/${{ github.repository }}
    script: |
      const { readFileSync } = await import("node:fs");
      const { pathToFileURL } = await import("node:url");
      const directory = process.env.SECURITY_NATIVE_DIR;
      const validator = await import(pathToFileURL(`${directory}/ci-security.mjs`).href);
      const scope = JSON.parse(readFileSync(`${directory}/security-report-scope.json`, "utf8"));
      const page = validator.readWarningPage(`${directory}/ci-security`, scope, offset, limit);
      return {
        ...page,
        ciRunUrl: `${process.env.SECURITY_REPOSITORY_URL}/actions/runs/${page.ci.runId}`,
        proposalArtifact: "security-ci-warning-dispositions.json",
        reviewRunUrl: process.env.SECURITY_REVIEW_RUN_URL,
      };

  propose-ci-warning-decisions:
    description: 'Record fix-or-ignore proposals for one to twenty known CI warnings. These are owner/coding-agent handoff proposals, not applied fixes or suppressions.'
    inputs:
      decisions_json:
        type: string
        required: true
        description: 'JSON array with id, decision (fix/ignore), relatedToPr (introduced/existing-related/unrelated/uncertain), reason and proposal. Maximum 10 KiB.'
    env:
      SECURITY_NATIVE_DIR: ${{ runner.temp }}/gh-aw
    script: |
      const { readFileSync } = await import("node:fs");
      const { pathToFileURL } = await import("node:url");
      const directory = process.env.SECURITY_NATIVE_DIR;
      const validator = await import(pathToFileURL(`${directory}/ci-security.mjs`).href);
      const scope = JSON.parse(readFileSync(`${directory}/security-report-scope.json`, "utf8"));
      return validator.proposeWarningDecisions(`${directory}/ci-security`, scope, decisions_json);

  submit-security-report:
    description: 'Validate and write one report-only guidance result to its fixed native destination; accepts data, never commands.'
    inputs:
      report_json:
        type: string
        required: true
        description: 'Complete guide-mode report JSON preserving immutable identity, with an empty patch array and no proposed fix or source approval.'
      summary_markdown:
        type: string
        required: true
        description: 'Agent-authored Markdown using the skill template, maximum 10 KiB UTF-8. No commit placeholders or claims of built, tested, or Fixed.'
    env:
      SECURITY_NATIVE_DIR: ${{ runner.temp }}/gh-aw
    script: |
      const { readFileSync } = await import("node:fs");
      const { pathToFileURL } = await import("node:url");
      const directory = process.env.SECURITY_NATIVE_DIR;
      const validator = await import(pathToFileURL(`${directory}/security-review-check.mjs`).href);
      const scope = JSON.parse(readFileSync(`${directory}/security-report-scope.json`, "utf8"));
      if (scope.mode !== "guide") throw new Error("Hosted Security is report-only.");
      return validator.submitSecurityReport(report_json, scope, "/tmp/gh-aw/agent/security-findings.json", summary_markdown);

  read-security-diff:
    description: 'Read a bounded version-1 immutable diff page. Start at offset 0 and follow nextOffset with the SAME paths_json until null; one page is not complete coverage.'
    inputs:
      paths_json:
        type: string
        default: '[]'
        description: 'JSON array of up to 20 normalized repository paths; empty selects the complete immutable diff for paging.'
      offset:
        type: number
        default: 0
        description: 'Nonnegative integer UTF-16 offset returned as nextOffset by the preceding page, or 0 for the first page.'
    env:
      SECURITY_NATIVE_DIR: ${{ runner.temp }}/gh-aw
      SECURITY_WORKSPACE: ${{ github.workspace }}
    script: |
      const { readFileSync } = await import("node:fs");
      const { pathToFileURL } = await import("node:url");
      const directory = process.env.SECURITY_NATIVE_DIR;
      const validator = await import(pathToFileURL(`${directory}/security-review-check.mjs`).href);
      const scope = JSON.parse(readFileSync(`${directory}/security-report-scope.json`, "utf8"));
      return validator.readSecurityDiffPage(scope, JSON.parse(paths_json), offset, process.env.SECURITY_WORKSPACE);

  read-security-source:
    description: 'Read a bounded source range from immutable Git blobs, never filesystem commands or executable scripts.'
    inputs:
      revision:
        type: string
        required: true
        description: 'Immutable revision to read: base or head.'
      path:
        type: string
        required: true
      start_line:
        type: number
        default: 1
        description: 'Positive integer first line, inclusive.'
      end_line:
        type: number
        default: 400
        description: 'Positive integer last line, inclusive; the range may cover at most 800 lines.'
    env:
      SECURITY_NATIVE_DIR: ${{ runner.temp }}/gh-aw
      SECURITY_WORKSPACE: ${{ github.workspace }}
    script: |
      const { readFileSync } = await import("node:fs");
      const { pathToFileURL } = await import("node:url");
      const directory = process.env.SECURITY_NATIVE_DIR;
      const validator = await import(pathToFileURL(`${directory}/security-review-check.mjs`).href);
      const scope = JSON.parse(readFileSync(`${directory}/security-report-scope.json`, "utf8"));
      return { revision, path, source: validator.readSecuritySource(scope, revision, path, start_line, end_line, process.env.SECURITY_WORKSPACE) };

---
