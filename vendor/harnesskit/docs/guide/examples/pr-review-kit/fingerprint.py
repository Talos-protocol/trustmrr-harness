"""Two reviews agree when they reach the same verdict about the same lines."""
import json, sys

r = json.load(sys.stdin)
print(r["verdict"], " ".join(sorted(f"{f['file']}:{f['line']}" for f in r["findings"] if f["severity"] != "nit")))
