#!/usr/bin/env python3
"""Validate hosted accessibility producer delivery and stage bounded PR context.

Human Markdown is passed through unchanged, not parsed or rendered.
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys


def prior_reviews(repository, number):
    """Bounded existing PR evidence, not a novelty classifier or instruction source."""
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository) or number < 1:
        raise ValueError("review context requires a repository and positive PR number")
    endpoint = f"repos/{repository}/pulls/{number}/comments?per_page=20&sort=updated&direction=desc"
    result = {"repository": repository, "pr_number": number, "endpoint": endpoint,
              "coverage": "unavailable", "comments": []}
    try:
        comments = json.loads(subprocess.check_output(
            ["gh", "api", endpoint], timeout=30, stderr=subprocess.PIPE))
        if not isinstance(comments, list):
            raise ValueError("review comments response must be an array")
        # Keep reply IDs so acknowledgements are not confused with allegations.
        # Bound prompt input; links retain access to any clipped evidence.
        fields = ("id", "in_reply_to_id", "path", "line", "commit_id", "body",
                  "html_url", "created_at", "updated_at")
        result["comments"] = [
            {**{field: item.get(field) for field in fields if field != "body"},
             "body": (item.get("body") or "")[:2000],
             "body_truncated": len(item.get("body") or "") > 2000,
             "source_commit_url": f"https://github.com/{repository}/commit/{item['commit_id']}"
             if isinstance(item.get("commit_id"), str) and re.fullmatch(r"[0-9a-fA-F]{40}", item["commit_id"]) else None,
             "author": item.get("user", {}).get("login")}
            for item in comments[:20]
        ]
        result["coverage"] = "limited" if (
            len(comments) >= 20 or any(item["body_truncated"] for item in result["comments"])) else "available"
    except (subprocess.SubprocessError, OSError, ValueError, TypeError, AttributeError):
        result["reason"] = "Existing PR review comments could not be read; novelty and disposition are unknown."
    return result


def native(text, no_axe=False, require_axe=False):
    match = re.fullmatch(r"# Native checks: (Axe\.Windows|None)\n\n\S[\s\S]*", text)
    if not match:
        raise ValueError("invalid native-check selection")
    if no_axe and match.group(1) == "Axe.Windows":
        raise ValueError("cannot select Axe.Windows without downloaded CI evidence")
    if require_axe and match.group(1) != "Axe.Windows":
        raise ValueError("must select Axe.Windows when exact-head CI Axe evidence is present")
    if len(text.encode("utf-8")) > 16384:
        raise ValueError("native selection exceeds 16 KiB")


def validate_axe_citation(summary_markdown, ci_run_id=None):
    if not re.search(r"\bAxe(?:\.Windows)?\b", summary_markdown, re.IGNORECASE):
        raise ValueError("summary must cite CI Axe.Windows evidence when available")
    if ci_run_id and str(ci_run_id) not in summary_markdown:
        raise ValueError(f"summary must cite CI run {ci_run_id} when CI Axe evidence is present")


def read_output(path, limit):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"missing regular producer output: {path.name}")
    if path.stat().st_size > limit:
        raise ValueError(f"producer output exceeds {limit} bytes: {path.name}")
    text = path.read_text(encoding="utf-8")
    if not text.lstrip("\ufeff").strip():
        raise ValueError(f"empty producer output: {path.name}")
    return text


def deep(path, no_axe=False):
    report = json.loads(read_output(path / "final.json", 1048576))
    required = {"version", "source_sha", "runtime_checks", "findings", "patch_files"}
    if not isinstance(report, dict) or not required.issubset(report):
        raise ValueError("incomplete deep structured output")
    if report["patch_files"] != [] or not isinstance(report["findings"], list) or any(
        not isinstance(finding, dict) or finding.get("disposition") == "fixed" or
        "repair_recipe" in finding for finding in report["findings"]
    ):
        raise ValueError("deep review may report findings, not source repairs")
    read_output(path / "deep-summary.md", 32768)
    native(read_output(path / "native-checks.md", 16384), no_axe)
    return "Complete"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=("deep", "context"))
    parser.add_argument("path", type=Path)
    parser.add_argument("--no-axe", action="store_true")
    parser.add_argument("--producer-outcome")
    parser.add_argument("--repository")
    parser.add_argument("--pr-number", type=int)
    args = parser.parse_args()
    if args.kind == "context":
        if not args.repository or args.pr_number is None:
            parser.error("context requires --repository and --pr-number")
        args.path.parent.mkdir(parents=True, exist_ok=True)
        args.path.write_text(json.dumps(prior_reviews(args.repository, args.pr_number),
                                        ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        return
    if args.producer_outcome != "success":
        raise ValueError(f"producer execution was {args.producer_outcome or 'unknown'}")
    print(deep(args.path, args.no_axe))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"No result: {error}", file=sys.stderr)
        sys.exit(1)
