import json, sys
order_id = json.load(sys.stdin)["order_id"]
orders = json.load(open("orders.json"))
if order_id not in orders:
    print(f"No order {order_id}.")
    sys.exit(1)
print(json.dumps(orders[order_id]))
