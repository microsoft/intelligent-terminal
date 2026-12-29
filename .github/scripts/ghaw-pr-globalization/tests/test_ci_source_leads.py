"""Replay the source-scope workflow step against immutable local Git revisions."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).parents[4]
CATALOG = ".github/scripts/ghaw-pr-globalization/globalization-leads.mjs"
LOCALE = "tools/wta/src/protocol/acp/prompt_context.rs"


class SourceLeadReceiptTests(unittest.TestCase):
    def test_reads_candidate_source_without_loading_candidate_tooling(self):
        ci = yaml.safe_load((ROOT / ".github/workflows/pr-ci-native.yml").read_text(encoding="utf-8"))
        steps = ci["jobs"]["performance-scope"]["steps"]
        checkout = next(step for step in steps if step.get("id") == "source-tools")
        self.assertEqual(checkout["with"]["ref"], "${{ github.event.pull_request.base.sha }}")
        body = next(step["run"] for step in steps if step.get("id") == "source-scope")

        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            worktree = root / "repo"
            worktree.mkdir()

            def git(*args):
                return subprocess.check_output(
                    ["git", "-c", "user.name=fixture", "-c", "user.email=fixture@example.test",
                     "-c", "commit.gpgsign=false", "-c", "core.hooksPath=.", *args],
                    cwd=worktree, text=True, timeout=15).strip()

            def write(path, content):
                target = worktree / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(content, encoding="utf-8")

            def commit():
                git("add", ".")
                git("commit", "--quiet", "-m", "fixture")
                return git("rev-parse", "HEAD")

            git("init", "--quiet")
            git("remote", "add", "origin", ".")
            write(LOCALE, "fn user_locale_tag() -> String {\n    rust_i18n::locale().to_string()\n}\n")
            base = commit()
            write(CATALOG, (ROOT / CATALOG).read_text(encoding="utf-8"))
            policy = commit()
            write(CATALOG, "throw Error('Candidate tool must never execute');\n")
            write(LOCALE, "fn user_locale_tag() -> String {\n    rust_i18n::locale()[..5].to_string()\n}\n")
            head = commit()
            git("checkout", "--quiet", "--detach", policy)

            script = root / "scope.ps1"
            script.write_text(body, encoding="utf-8")
            env = {**os.environ, "RUNNER_TEMP": str(root), "GITHUB_REPOSITORY": "owner/repo",
                   "GITHUB_RUN_ID": "47", "GITHUB_RUN_ATTEMPT": "2", "PR_NUMBER": "31",
                   "POLICY_SHA": policy, "EXPECTED_HEAD_SHA": head, "COMPARISON_BASE_SHA": base,
                   "GITHUB_STEP_SUMMARY": str(root / "summary")}
            result = subprocess.run(["pwsh", "-NoProfile", "-File", str(script)], cwd=worktree,
                                    env=env, capture_output=True, text=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            receipt = json.loads((root / "source-review-evidence.json").read_text(encoding="utf-8"))
            self.assertEqual((receipt["headSha"], receipt["comparisonBase"], receipt["runAttempt"]), (head, base, 2))
            leads = receipt["data"]["globalizationLeads"]
            self.assertEqual(leads["status"], "advisory")
            self.assertEqual([(row["ruleId"], row["path"], row["line"]) for row in leads["candidates"]],
                             [("GLOB-FULL-LOCALE-TAG", LOCALE, 2)])
            self.assertNotIn("GLOB-FULL-LOCALE-TAG", (root / "summary").read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
