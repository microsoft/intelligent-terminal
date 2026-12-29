# Globalization PR review

Use the **`globalization-review`** label to opt an open, non-draft,
same-repository PR targeting `main` into review. The label must be applied by
a person with write, maintain, or admin access.

| What you see | What to check |
| --- | --- |
| No review after adding the label | Check that `PR CI` succeeded for the current commit. If CI was still running when the label was applied, its completion triggers the review. An unrelated change can skip review. |
| A new commit after the review | The label stays active until removed. The next eligible commit gets its own review; a report on the previous commit is not a verdict on this one. |
| CI shows no globalization leads | The four checks look for specific locale-tag, encoding, RTL, and billing-format patterns on added lines. They do not establish Unicode conformance or Windows UI behavior. The optional WTA locale-tag test covers one ACP text boundary. |
| A report asks for a Windows check | The reviewer traced a source concern but did not run the proposed RTL, layout, or IME check. Treat it as unverified, not a confirmed regression or a pass. |

Find the run under **gh-aw PR review: Globalization** in Actions. Check the
commit in the report and the CI attempt before using it. See the
[workflow](../../.github/workflows/ghaw-pr-globalization.md) for admission and
evidence handling, and the [skill](../../.github/skills/functional-globalization-review/SKILL.md)
for the review method.

The [trusted controller](../../.github/workflows/ghaw-pr-globalization-controller.yml)
calls the worker at the same revision. Label events and successful PR CI
completions share the branch-and-head queue. The worker checks the live PR,
authorized opt-in, and exact CI attempt before inference.

The detector-gated publisher accepts one complete normalized report and no
ingestion errors or competing outcomes. Recognized tool probes may be filtered
and recoverable JSON syntax may be repaired by gh-aw. A no-op is not a report;
an incomplete result, unparseable or schema-invalid output, or duplicate report
cannot publish. Only the publisher chooses the target, rechecks live opt-in
and PR identity, and submits a non-blocking `COMMENT` at the admitted head.
It reads the admission artifact from the same workflow run and attempt;
a publication-only rerun without that attempt's admission will not post.
