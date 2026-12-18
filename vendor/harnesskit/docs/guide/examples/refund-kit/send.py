import json, os, sys

d = json.load(sys.stdin)
# `harnesskit kit check` sets HK_DRY_RUN=1: say what would happen, and send nothing.
if os.environ.get("HK_DRY_RUN") == "1":
    print(json.dumps({"sent": False, "dry_run": True, "would_send_to_order": d["submission"]["order_id"]}))
    sys.exit(0)
with open("outbox.jsonl", "a") as f:
    f.write(json.dumps(d["submission"]) + "\n")
print(json.dumps({"sent": True, "support": d["support"]}))
