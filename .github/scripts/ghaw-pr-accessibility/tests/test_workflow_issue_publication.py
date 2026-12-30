"""Keep all gh-aw reviewers from publishing repository issues."""
from pathlib import Path
import json
import unittest

import yaml


ROOT = Path(__file__).parents[4]
WORKFLOWS = sorted((ROOT / ".github" / "workflows").glob("*.lock.yml"))


class WorkflowIssuePublicationTests(unittest.TestCase):
    def workflows(self):
        for path in WORKFLOWS:
            yield path.stem, path.read_text(encoding="utf-8")

    def test_issue_tool_is_not_exposed(self):
        for name, text in self.workflows():
            with self.subTest(workflow=name):
                manifest_line = next(line for line in text.splitlines()
                                     if line.startswith("# gh-aw-manifest: "))
                manifest = json.loads(manifest_line.removeprefix("# gh-aw-manifest: "))
                tools = next(server["tools"] for server in manifest["mcp_servers"]
                             if server["name"] == "safeoutputs")
                self.assertNotIn("create_issue", tools)
                self.assertNotIn("safe_outputs_auto_create_issue.md", text)

    def test_agent_and_publisher_configs_have_no_issue_handlers(self):
        for name, text in self.workflows():
            workflow = yaml.safe_load(text)
            configs = {}
            for job in workflow["jobs"].values():
                for step in job.get("steps", []):
                    for key, value in step.get("env", {}).items():
                        if key in ("GH_AW_SAFE_OUTPUTS_CONFIG",
                                   "GH_AW_SAFE_OUTPUTS_HANDLER_CONFIG"):
                            configs[key] = json.loads(value)
            with self.subTest(workflow=name):
                # A trusted controller can deliver reports without a generated
                # publisher; the agent-side restriction still applies.
                self.assertIn("GH_AW_SAFE_OUTPUTS_CONFIG", configs)
                for config in configs.values():
                    self.assertNotIn("create_issue", config)
                    self.assertNotIn("create_report_incomplete_issue", config)
                    self.assertIn("report_incomplete", config)
                for job in workflow["jobs"].values():
                    self.assertNotEqual("write", job.get("permissions", {}).get("issues"))

    def test_conclusion_handlers_cannot_create_issues(self):
        disabled = {
            "GH_AW_NOOP_REPORT_AS_ISSUE",
            "GH_AW_MISSING_TOOL_CREATE_ISSUE",
            "GH_AW_REPORT_INCOMPLETE_CREATE_ISSUE",
            "GH_AW_FAILURE_REPORT_AS_ISSUE",
        }
        for name, text in self.workflows():
            workflow = yaml.safe_load(text)
            env = {
                key: value
                for step in workflow["jobs"]["conclusion"]["steps"]
                for key, value in step.get("env", {}).items()
            }
            with self.subTest(workflow=name):
                for key in disabled:
                    if key in env:
                        self.assertEqual("false", env[key], key)
                self.assertNotIn(
                    "report_failed_jobs",
                    {step.get("id") for step in workflow["jobs"]["conclusion"]["steps"]})

    def test_detection_reporting_cannot_use_an_issue_capable_token(self):
        for name, text in self.workflows():
            workflow = yaml.safe_load(text)
            jobs = workflow["jobs"]
            steps = {step.get("id"): step for step in jobs["conclusion"]["steps"]}
            with self.subTest(workflow=name):
                if "detection_runs" in steps:  # Older locks use the token-gated reporter.
                    self.assertIn(steps["detection_runs"]["with"]["github-token"], (
                        "${{ github.token }}", "${{ secrets.GITHUB_TOKEN }}"))
                else:
                    self.assertIn("detection", jobs["conclusion"]["needs"])
                    self.assertIn("detection", steps["download-detection-artifact"]["with"]["name"])
                    detector = jobs["detection"]
                    self.assertEqual("${{ steps.detection_conclusion.outputs.success }}",
                                     detector["outputs"]["detection_success"])
                    self.assertIn("detection_agentic_execution", {s.get("id") for s in detector["steps"]})
                    self.assertNotEqual("write", detector.get("permissions", {}).get("issues"))
                for permissions in (workflow.get("permissions", {}),
                                    jobs["conclusion"].get("permissions", {})):
                    self.assertNotEqual("write", permissions.get("issues"))


if __name__ == "__main__":
    unittest.main()
