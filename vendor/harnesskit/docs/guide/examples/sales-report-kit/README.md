# Example kit: sales figures with house rules

The built-in `analyze` kit plus one check that knows which orders count as revenue. Explained in the [Kit cookbook](../../14-kit-cookbook.md#add-your-rules-to-a-built-in-kit).

| File | Role |
|---|---|
| `kit.json` | the spec: `"extends": "analyze"`, the house rules as instructions, one hard check |
| `rules.py` | hard check: a query over `orders` excludes test orders and counts only paid ones |
| `tests.json` | samples for `kit check`, run against `data/` |
| `data/orders.csv` | sample data |

```bash
npx harnesskit kit check kit.json --strict
npx harnesskit run --harness kit.json --workspace data --agent claude-code \
  --task "What was our revenue in March 2026, in dollars?"
```
