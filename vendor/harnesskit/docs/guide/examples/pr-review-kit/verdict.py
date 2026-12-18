"""Hard check: the verdict follows from the findings."""
import json, sys

review = json.load(sys.stdin)
blocking = [f for f in review["findings"] if f["severity"] in ("bug", "risk")]
if review["verdict"] == "approve" and blocking:
    print(f"The verdict is approve, but {len(blocking)} finding(s) are bugs or risks. "
          "Either request changes, or lower the severity of findings that do not block.")
    sys.exit(1)
if review["verdict"] == "request_changes" and not blocking:
    print("The verdict is request_changes, but no finding is a bug or a risk. "
          "Approve, or name the problem that blocks the change.")
    sys.exit(1)
