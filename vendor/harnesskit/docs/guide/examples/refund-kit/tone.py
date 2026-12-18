import json, sys
m = json.load(sys.stdin)["message"].lower()
if "sorry" not in m and "thank" not in m:
    print("Thank the customer or apologise for the trouble.")
    sys.exit(1)
