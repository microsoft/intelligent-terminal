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

Find the run under **Functional Globalization Review** in Actions. Check the
commit in the report and the CI attempt before using it. See the
[workflow](../../.github/workflows/ghaw-pr-globalization.md) for admission and
evidence handling, and the [skill](../../.github/skills/functional-globalization-review/SKILL.md)
for the review method.
