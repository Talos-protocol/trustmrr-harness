"""Hard check: every finding points at a line that exists.

A review that cites src/cart.py:412 in a 9-line file is wrong on evidence anyone can
check, so this blocks. It runs in the workspace root (the repository under review).
"""
import json, os, sys

review = json.load(sys.stdin)
problems = []
for f in review["findings"]:
    path = f["file"]
    if os.path.isabs(path) or ".." in path.split("/"):
        problems.append(f"{path}: give the path from the repository root.")
        continue
    if not os.path.isfile(path):
        problems.append(f"{path}: there is no such file in the repository.")
        continue
    try:
        with open(path, encoding="utf-8", errors="replace") as fh:
            lines = sum(1 for _ in fh)
    except OSError as e:
        print(f"Cannot read {path}: {e}")
        sys.exit(2)  # could not run: not the review's fault
    if f["line"] > lines:
        problems.append(f"{path}:{f['line']}: the file has only {lines} lines.")
if problems:
    print("These findings point at places that do not exist:\n- " + "\n- ".join(problems))
    sys.exit(1)
