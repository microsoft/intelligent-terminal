"""Exercise the existing native test step's receipt, without running Cargo."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).parents[4]


class LocaleReceiptTests(unittest.TestCase):
    def test_records_only_the_observed_wta_locale_unit_in_a_successful_suite(self):
        ci = yaml.safe_load((ROOT / ".github/workflows/pr-ci-native.yml").read_text(encoding="utf-8"))
        body = next(step["run"] for step in ci["jobs"]["rust"]["steps"]
                    if step.get("name") == "Test all x64 Rust units")
        mock = """
function cargo {
    if ($args[-1] -eq 'tools\\wta\\Cargo.toml') {
        $env:FIXTURE_LINE
        $global:LASTEXITCODE = [int]$env:FIXTURE_EXIT
    } else {
        $global:LASTEXITCODE = 0
    }
}
"""
        unit = "test protocol::acp::prompt_context::tests::user_locale_tag_returns_current_locale_verbatim ... "
        for line, code, expected in [(unit + "ok", 0, "passed"),
                                     (unit + "ignored", 0, "not-observed"),
                                     (unit + "ok", 1, None)]:
            with self.subTest(expected=expected), tempfile.TemporaryDirectory() as root:
                root = Path(root)
                script = root / "rust-step.ps1"
                script.write_text(mock + body, encoding="utf-8")
                env = {**os.environ, "RUNNER_TEMP": str(root), "GITHUB_REPOSITORY": "owner/repo",
                       "GITHUB_RUN_ID": "47", "GITHUB_RUN_ATTEMPT": "2", "PR_NUMBER": "31",
                       "EXPECTED_HEAD_SHA": "a" * 40, "COMPARISON_BASE_SHA": "b" * 40,
                       "FIXTURE_LINE": line, "FIXTURE_EXIT": str(code)}
                result = subprocess.run(["pwsh", "-NoProfile", "-File", str(script)], env=env,
                                        capture_output=True, text=True, timeout=30)
                self.assertEqual(result.returncode, code, result.stderr)
                receipt = root / "source-review-evidence.json"
                if expected is None:
                    self.assertFalse(receipt.exists())
                else:
                    data = json.loads(receipt.read_text(encoding="utf-8"))
                    self.assertEqual(data["headSha"], env["EXPECTED_HEAD_SHA"])
                    self.assertEqual(data["runAttempt"], 2)
                    self.assertEqual(data["data"]["globalization"]["status"], expected)


if __name__ == "__main__":
    unittest.main()
