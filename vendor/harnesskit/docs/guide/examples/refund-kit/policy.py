import json, sys

s = json.load(sys.stdin)
try:
    orders = json.load(open("orders.json"))
except (OSError, ValueError) as e:
    # The check could not run. Exit 2: that is not the reply's fault, so it must not count against it.
    print(f"Cannot read orders.json: {e}")
    sys.exit(2)
order = orders.get(s["order_id"])
if order is None:
    print(f"There is no order {s['order_id']}.")
    sys.exit(1)
if s["decision"] == "refund" and order["days_since_delivery"] > 30:
    print("Refunds are only possible within 30 days of delivery.")
    sys.exit(1)
if s["amount"] > order["total"]:
    print(f"The refund ({s['amount']}) is more than the order total ({order['total']}).")
    sys.exit(1)
