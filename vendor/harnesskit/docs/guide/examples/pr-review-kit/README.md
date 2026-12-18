# Example kit: pull request review

A read-only reviewer whose findings must point at real lines. Explained in the [Kit cookbook](../../14-kit-cookbook.md#review-a-change).

| File | Role |
|---|---|
| `kit.json` | the spec: a read-only workspace, the review's shape, three checks, landing |
| `findings.py` | hard check: every finding names a file and line that exist |
| `verdict.py` | hard check: the verdict follows from the findings |
| `specific.py` | soft check: a finding says what goes wrong, not that something might |
| `fingerprint.py` | lets two reviews be compared: same verdict, same lines |
| `write_review.py` | landing: writes `REVIEW.md` (nothing when `HK_DRY_RUN=1`) |
| `tests.json` | samples for `kit check`, run against `fixture/` |

```bash
npx harnesskit kit check kit.json --strict                      # prove it, no model needed
npx harnesskit run --harness kit.json --workspace fixture --agent claude-code \
  --task "Review the change to src/cart.py: total() now takes a discount."
```
