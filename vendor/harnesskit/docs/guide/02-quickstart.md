# 2 · Quickstart

Five minutes, from an empty folder to a bug fixed under the harness. You need Node 22.18+ and, for steps 4 and 5, [Claude Code](https://claude.com/claude-code) signed in. Step 6 shows other models.

## 1. A project with a bug

```bash
mkdir shop && cd shop && git init -q
cat > shop.py <<'PY'
def total(items):
    """items: (price, quantity) pairs."""
    return sum(price for price, quantity in items)
PY
cat > test_shop.py <<'PY'
from shop import total

def test_total_counts_quantity():
    assert total([(2, 3), (5, 1)]) == 11
PY
echo '{ "name": "shop", "private": true }' > package.json
```

(The `package.json` is only there so npm installs locally. Any project works, in any language.)

## 2. Install and connect your agent

```bash
npm i -D @hkkit/cli
npx harnesskit init --agent claude-code --starter-skills
npx harnesskit doctor
```

`init` writes `harnesskit.toml` and the Claude Code files (`.mcp.json` and `.claude/settings.json`). `--starter-skills` copies ten short skills into `.harness/skills/`, for example *reproduce before fixing* and *smallest change*. `doctor` should report everything `ok` or `note`.

Commit what `init` wrote, so teammates and CI get the same setup. Its `.gitignore` entries already keep the local state out (`.harness/memory`, `.harness/runs` and so on):

```bash
git add -A && git commit -qm "Set up HarnessKit"
```

## 3. Give your agent the task

Open Claude Code in the folder (`claude`). Check that the `harnesskit` server is connected with `/mcp`, then ask:

> total() ignores the quantity; fix it

What happens:
1. Claude Code calls `hk_start` with the task. It gets back:
   - `shop.py` and the definitions related to the task;
   - the failing test, `test_total_counts_quantity`;
   - the skills that fit;
   - what shared memory recalls (nothing yet).
2. It edits the file. The edit goes through the project's policy, both through HarnessKit's `fs_edit` and through Claude Code's own `Edit`, via the native hook.
3. It calls `submit`. The harness checks three things:
   - a file changed;
   - the file still parses;
   - no test that passed before now fails.

   The test that failed before now passes, so the result is **verified** and accepted.
4. If a check had failed, `submit` would have said exactly what to fix. Claude Code fixes it and submits again.

## 4. The same task from the terminal, on the model ladder

Undo the fix (`git checkout shop.py`), then:

```bash
npx harnesskit run --agent claude-code --task "total() ignores the quantity; fix it"
```

The cheapest model on the ladder (Haiku) tries first, in a Claude Code session that uses only the harness's tools. The test proves its fix, so the ladder stops there. On stderr you get a one-line summary like `haiku (accept, $0.0071) · accepted · $0.0071`, and on stdout the full record as JSON, including the ladder id. On a harder task, the conductor might check Haiku's result with a second run or a Sonnet review, or move up to Sonnet or Opus. Each stronger model continues from what the weaker one tried.

## 5. Look at what was recorded

```bash
npx harnesskit runs                 # every run, newest first
npx harnesskit runs show <id>       # one run's result and its last events
npx harnesskit models               # what the conductor has learned per kind of task
npx harnesskit memory review        # notes agents proposed: accept or reject each
```

## 6. Without Claude Code

`harnesskit run` can also call a model API directly. HarnessKit then runs the loop itself (embedded mode):

```bash
export ANTHROPIC_API_KEY=…
npx harnesskit run --model anthropic:claude-haiku-5-5 --task "total() ignores the quantity; fix it"

# A local model through Ollama (no key needed)
npx harnesskit run --model openai-compatible:ollama/qwen3-coder --task "total() ignores the quantity; fix it"
```

To skip `--model` every time, set `[harness] model = "anthropic:claude-haiku-5-5"` in `harnesskit.toml`. [Models](05-models.md) lists every provider.

## Where to go next

- Other agents (Codex, Cursor, Copilot, Antigravity, Devin): [Agents](03-agents.md).
- Kits for triage, research, data and planning: [The kits](04-kits.md).
- Your project's conventions as skills: [Skills](07-skills.md).
- Protected paths, and blocking deploys: [Hooks and policy](09-hooks-and-policy.md).
