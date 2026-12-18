"""Landing: write the accepted review to REVIEW.md in the repository."""
import json, os, sys

landed = json.load(sys.stdin)
review, support = landed["submission"], landed["support"]
lines = [f"# Review: {review['verdict'].replace('_', ' ')}", "", review["summary"], ""]
for f in review["findings"]:
    lines.append(f"- **{f['severity']}** `{f['file']}:{f['line']}`: {f['comment']}")
lines += ["", f"_Checked by HarnessKit: {support}._", ""]
if os.environ.get("HK_DRY_RUN") == "1":
    print(json.dumps({"dry_run": True, "would_write": "REVIEW.md", "findings": len(review["findings"])}))
    sys.exit(0)
with open("REVIEW.md", "w", encoding="utf-8") as fh:
    fh.write("\n".join(lines))
print(json.dumps({"written": "REVIEW.md", "findings": len(review["findings"])}))
