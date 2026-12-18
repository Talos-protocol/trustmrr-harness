"""Hard check: a query over orders follows the house rules.

`extends: analyze` keeps the analyze kit's own checks (the SQL runs; the answer's numbers
come from its result). This adds what only this company knows: which orders count.
The submission is analyze's: {"sql": "...", "answer": "..."}.
"""
import json, re, sys

sql = re.sub(r"\s+", " ", json.load(sys.stdin)["sql"].lower())
if "orders" not in sql:
    sys.exit(0)  # the rules are about orders; other tables are not this check's business
problems = []
if not re.search(r"is_test\s*(=\s*0|<>\s*1|!=\s*1|is\s+not\s+1)|not\s+is_test", sql):
    problems.append("it counts test orders: filter on is_test = 0")
if re.search(r"\b(sum|avg|total)\s*\(", sql) and "amount_cents" in sql and not re.search(r"status\s*=\s*'paid'", sql):
    problems.append("it adds up orders that are not revenue: filter on status = 'paid'")
if problems:
    print("The final query breaks the house rules: " + "; ".join(problems) + ".")
    sys.exit(1)
