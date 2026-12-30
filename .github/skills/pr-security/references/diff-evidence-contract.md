# Immutable diff evidence contract

The trusted driver consumes machine events, not assistant prose, for native
evidence. The pinned **Copilot CLI 1.0.90** ships
`schemas/session-events.schema.json`:

- `ToolExecutionStartData` names the tool, arguments and call ID.
- `ToolExecutionCompleteData` correlates the call ID and success.
- `ToolExecutionCompleteResult.contents` contains native returned blocks.
  `content` is model-facing text explicitly allowed to be truncated;
  `detailedContent` is UI text, not an authoritative native receipt.

The driver requires exactly one native text block containing a JSON object,
matching successful tool identity/correlation, and **identical model-facing
text**. There is no `content`/`detailedContent` fallback. Thus native delivery
alone cannot bypass a shortened model view. Missing or incompatible fields
fail closed. The driver launch pins `--no-auto-update --prefer-version 1.0.90`;
changing that pin requires refreshing producer compatibility proof.

## Repository-owned diff page, version 1

`readSecurityDiffPage` is the authoritative producer used by
`shared/ghaw-pr-security-tools.md`. It returns only:

| Field | Contract |
|---|---|
| `version` | Exactly `1` |
| `baseSha`, `headSha` | Immutable scope identities |
| `offset` | Requested nonnegative UTF-16 code-unit offset; initially zero |
| `totalLength` | Full selected immutable Git diff's UTF-16 length |
| `nextOffset` | First code unit after this page, or `null` at EOF |
| `diff` | Exact slice of the selected immutable Git diff |

Pages contain at most 4096 code units and 8192 serialized UTF-8 bytes, without
splitting surrogate pairs. These are native output bounds, not assumptions
about the CLI's truncation threshold. Equality at the consumer still verifies
actual model delivery. An empty diff requires its one empty page.

The driver recomputes each expected page from trusted Git bytes and requires
exact object equality, including version, identities and paging metadata.
Only a gap-free union of pages for the **same path selection** covers that
selection's changed-file/rename endpoints. Duplicate or cross-selection
fragments cannot fill a gap. Unsupported versions, altered bytes, missing pages
and projected/ambiguous results cannot complete or publish a review.

Coverage proves delivery of immutable evidence, **not reasoning quality**.
The independent reviewer still owns semantic source judgment. Its existing
final JSON (`SOURCE_PASS`/`FAIL`, immutable head, patch digest, bounded evidence)
is an explicit application decision contract, not a CLI-provided guarantee of
correct reasoning. The driver separately enforces native source/patch reads,
exact decision keys and bindings, protected-input stability, and the repair and
publication gates. No script infers approval from prose.

## Producer provenance and reproducible integration

The integration test executes the released CLI against a scripted localhost
OpenAI-compatible provider, with isolated configuration and no credentials.
It uses real Git blobs/diffs and the pinned gh-aw MCP wrapper. It asserts both
the emitted native blocks and the actual tool messages received by the provider.
The scripted provider is a transport oracle, **not an AI reviewer**.

Verified inputs:

- [CLI 1.0.90 release](https://github.com/github/copilot-cli/releases/tag/v1.0.90).
  Windows runtime asset `github-copilot-1.0.90-win32-x64.tgz` SHA-256:
  `2b2c23816461f7616eb16c7836af7701d6683367029405d51054c4366d1d41c0`.
  Extract this runtime asset, not the launcher-only npm package.
- Shipped event schema SHA-256:
  `c1b43f27c015b87bbb74072c6591227e860d6b1862aed9edecfe5aacd29a16c3`.
- [gh-aw-actions v1.4.8 matching wrapper](https://github.com/github/gh-aw-actions/blob/77d9990c6365a3aec005be071518ac236abafce5/setup/js/mcp_handler_process.cjs),
  `wrapMCPContent` emits `{content:[{type:"text",text:JSON.stringify(result)}]}`.
  File SHA-256:
  `809ddfb29a20320df19cc67bf8e1fed1ce2408d21b665cf1f7ccb772a2afa26a`.

Set `SECURITY_COPILOT_RUNTIME` to the extracted runtime's `package` directory
and `SECURITY_GHAW_PROCESS_MODULE` to that exact downloaded wrapper, then run:

```powershell
node --test .github/scripts/ghaw-pr-security/tests/security-review-diff-pages.test.mjs
```

The test verifies the schema/package and wrapper identities before execution.
Use the matching release runtime for the host OS/architecture. Without these
explicit artifacts, only this integration case is skipped; deterministic
paging/coverage negative controls still run. The real-producer case reproduces
the old unpaged model projection losing bytes, then verifies complete paged
delivery. Optionally point `SECURITY_BASELINE_DRIVER` at an isolated previous
driver and its adjacent modules to assert its rejection of the same captured
version-1 page events. No packages, models or credentials are installed.
