# 13 · Use your kit

You have a kit: one you [had built](11-build-a-kit.md), wrote [by hand](10-custom-kits.md), or copied from the [cookbook](14-kit-cookbook.md). This page shows every way to put it to work, and what to expect from each.

The examples use `.harness/kits/refund-replies/kit.json`. Wherever a built-in kit's name goes (`solve`, `locate`, …), the path of a spec goes too.

| You want to… | Use |
|---|---|
| Try it on one task | [`harnesskit run`](#from-the-terminal) |
| Have your agent use it in every session | [the project's default kit](#in-your-agent-every-session) |
| Keep the project's kit, and offer this one beside it | [a second MCP server](#in-your-agent-beside-the-projects-kit) |
| Run it on many tasks | [a loop, or CI](#on-many-tasks) |
| Trigger it from GitHub | [CI](#in-ci) |
| Call it from your own program | [Python or TypeScript](#from-python-or-typescript) |
| Use it for one task of a team | [a plan](#in-a-team) |

## From the terminal

```bash
npx harnesskit run --harness .harness/kits/refund-replies/kit.json --agent claude-code \
  --task "Customer on order A-1001: the blender arrived broken, I want my money back."
```

- `--agent claude-code` runs it on the [model ladder](05-models.md#the-ladder-opus-level-results-from-cheaper-models) through your Claude Code login: the cheapest model first, a stronger one only when the kit's checks say the result isn't good enough.
- `--model provider:model` runs it on one model's API instead.
- `--task-file request.txt` reads the task from a file. `--issue acme/shop#12` takes a GitHub issue.
- `--workspace DIR` is the folder the kit works on, when it isn't the project. Your tools, checks and landing step run there.

The result is JSON on stdout, and one summary line on stderr:

```text
harnesskit: run refund-reply-1f3a… finished in 3 steps, support verified
```

### Reading the result

| Field | Meaning |
|---|---|
| `outcome` | `finished` (the model delivered a result), `exhausted` (out of steps or attempts), `stopped`, `refused`, `error`. |
| `support` | `verified`: every check passed. `partial`: none failed, but one couldn't run. `unverified`: a soft check still fails, or the model stopped without finishing. `rejected`: a hard check still fails. |
| `submission` | The result, in the shape of your kit's finish schema. |
| `landed` | What your landing step printed. |
| `reason` | Why it ended that way, when it isn't obvious. |
| `run_id` | The run's record is in `.harness/runs/<run_id>/`. |

**A run with a result always reports it**, with its support. `rejected` does not mean "nothing happened": it means the last result still fails a hard check, and your landing step was still called with `"support": "rejected"`. Decide in the landing step what to do with it:

```python
landed = json.load(sys.stdin)
if landed["support"] != "verified":
    queue_for_a_person(landed["submission"])     # don't send what the checks didn't pass
    print(json.dumps({"queued_for_review": True}))
    sys.exit(0)
send(landed["submission"])
```

**Exit codes:** `0` unless the run ended in `error` (then `1`) or the command was wrong (`2`). A `rejected` result exits `0`, because the run itself worked. In a script, test the support:

```bash
npx harnesskit run --harness .harness/kits/refund-replies/kit.json --agent claude-code \
  --task-file request.txt --out result.json
test "$(jq -r .support result.json)" = verified || echo "needs a person"
```

On the ladder, stdout is the ladder's record: every attempt with its model, decision, cost and evidence, the final `support`, and `landed`.

## In your agent, every session

Make it the project's default kit. In `harnesskit.toml`:

```toml
[harness]
default = ".harness/kits/refund-replies/kit.json"
```

```bash
npx harnesskit sync        # the connected agents pick it up
```

From then on, in Claude Code, Codex, Cursor and the other [connected agents](03-agents.md):
1. The agent calls `hk_start` with the task, and gets your kit's instructions and tools.
2. It works with your tools (`order_lookup`), next to its own.
3. It finishes with your finish tool (`reply`). Your checks run. A refused result comes back with your check's message, and the agent fixes it.
4. An accepted result goes to your landing step.

You type no HarnessKit commands for this. Restart the agent after `sync` so it reloads the server.

A project has one default. If most of the work is code and the kit is for one job, keep `solve` as the default and add the kit beside it:

## In your agent, beside the project's kit

Add a second MCP server for the kit. For Claude Code, in `.mcp.json`:

```json
{
  "mcpServers": {
    "harnesskit": { "command": "npx", "args": ["--no-install", "harnesskit", "mcp", "--root", "${CLAUDE_PROJECT_DIR:-.}"] },
    "refunds": { "command": "npx", "args": ["--no-install", "harnesskit", "mcp", "--root", "${CLAUDE_PROJECT_DIR:-.}",
                                             "--harness", ".harness/kits/refund-replies/kit.json"] }
  }
}
```

Keep the `harnesskit` entry exactly as `init` wrote it. Copy it for the new one and add `--harness` with the spec's path. The agent now has both: ask it to "answer this refund request with the refunds tools".

`harnesskit sync` rewrites only its own entry and leaves yours alone. Other agents take the same command in their own MCP config (see [Agents](03-agents.md#what-each-agent-gets)).

## On many tasks

A run is one task. For a batch, loop:

```bash
mkdir -p results
for f in inbox/*.txt; do
  npx harnesskit run --harness .harness/kits/refund-replies/kit.json --agent claude-code \
    --task-file "$f" --out "results/$(basename "$f" .txt).json"
done
jq -r '[input_filename, .support] | @tsv' results/*.json
```

- Each run is independent and recorded, so a batch that stops can continue where it stopped: skip the tasks that already have a result file.
- To run several at once, start them in parallel (`xargs -P 4`). Runs don't share state, except what your own tools and landing step write. If two runs can land on the same thing, make landing safe to repeat.
- `npx harnesskit runs --week` lists them afterwards with outcome, support, steps and tokens.

## In CI

```yaml
# .github/workflows/review.yml
name: review
on: pull_request
jobs:
  review:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with: { fetch-depth: 0 }
      - uses: actions/setup-node@v4
        with: { node-version: 22 }
      - run: npm ci
      - run: npx harnesskit kit check .harness/kits/pr-review/kit.json --strict
      - name: Review the change
        env:
          ANTHROPIC_API_KEY: ${{ secrets.ANTHROPIC_API_KEY }}
        run: |
          git diff --name-only origin/${{ github.base_ref }}... > changed.txt
          npx harnesskit run --harness .harness/kits/pr-review/kit.json \
            --model anthropic:claude-sonnet-5-5 --memory run \
            --task "Review this change. Files changed: $(tr '\n' ' ' < changed.txt)" --out review.json
          test "$(jq -r .support review.json)" != rejected
```

What matters in CI:
- **Use `--model` with an API key.** The ladder needs a signed-in Claude Code, which a CI runner doesn't have.
- **`--memory run`** keeps the run from reading or writing the project's shared memory, which isn't on the runner.
- **Check the kit first** (`kit check --strict`): no model, no key, a few seconds.
- **The sandbox:** on Linux it needs `bubblewrap` (`sudo apt-get install -y bubblewrap`). Without it, `sandbox = "auto"` runs the model's commands unsandboxed and says so; `--sandbox os` refuses to start instead.
- **Untrusted text** (an issue, a pull request body) should come in with `--issue`, which fences it, not pasted into `--task`.

## From Python or TypeScript

```python
from harnesskit import Harness

h = Harness(".harness/kits/refund-replies/kit.json", root=".", model="anthropic:claude-haiku-5-5")
result = h.run("Customer on order A-1001: the blender arrived broken, I want my money back.")

if result["support"] == "verified":
    print(result["submission"]["message"])
else:
    print("needs a person:", result["reason"])
```

```ts
import { Harness } from "@hkkit/cli";

const h = new Harness(".harness/kits/refund-replies/kit.json", { root: ".", model: "anthropic:claude-haiku-5-5" });
const result = await h.run("Customer on order A-1001: the blender arrived broken, I want my money back.");
console.log(result.support, result.submission);
```

From code you can add to a kit without editing it: one more tool, a stricter check, a hook, your own landing function. The spec's commands and your functions run together. See [From code](15-from-code.md).

## In a team

A [team plan](06-teams.md#write-the-plan-yourself) can give one task your kit:

```json
{
  "tasks": [
    { "id": "review", "task": "Review the checkout change.", "files": ["REVIEW.md"],
      "harness": ".harness/kits/pr-review/kit.json" }
  ]
}
```

## What the ladder does with your kit

On `--agent claude-code`, the [conductor](05-models.md#the-conductor) decides after each model's attempt. Three fields in your spec change what it does:

| Your spec says | The ladder then |
|---|---|
| a check with `"proof": true` passes | accepts the result without a second opinion |
| nothing is marked `proof` | treats a passing result as "nothing looks wrong", and may confirm it with a second run or a review |
| `"irreversible": true` | has every model work in draft, lands the accepted result **once**, and never runs it twice to compare |
| a `"fingerprint"` command | can compare two independent attempts ("the same decision and amount") instead of paying for a review |

So: mark a check `proof` only when its pass really settles that the result is right. Mark the kit `irreversible` whenever landing can't be repeated safely.

`--shadow` drafts without landing, for trying a kit beside the person who does the job today:

```bash
npx harnesskit run --harness .harness/kits/refund-replies/kit.json --agent claude-code --shadow --task-file request.txt
```

## Changing a kit you use

1. Edit the spec or a script.
2. Add a sample for what you changed. A bug in a check is fixed with a sample that fails before the fix.
3. `npx harnesskit kit check <spec> --strict`.
4. `npx harnesskit sync`, if it is the project's default, and restart your agents.
5. Bump `"version"` in the spec. Every run records it, so you can tell which results came from which version.

To see what a change does to results the kit already produced, turn them into samples. Every run keeps its result:

```bash
jq .submission .harness/runs/<run-id>/result.json      # paste it into tests.json as a check sample
```

A result a person later found wrong is the best failing sample there is.

## Sharing a kit

A kit is a folder. To use one in several repositories:
- copy the folder, or keep it in a shared repository and add it as a git submodule or a package;
- refer to scripts as `"$HK_SPEC_DIR/…"` so the kit works wherever it is put;
- keep what differs per project (paths, URLs, limits) in environment variables or in a file in the workspace, not in the scripts;
- never put a secret in a spec: commands inherit your environment, so read `os.environ["CRM_TOKEN"]` in the script.

## Edge cases

| Situation | What happens |
|---|---|
| The spec path is relative | It is looked up from the current folder, then from the project root. |
| A tool takes longer than 120 seconds | It is stopped and the model sees an error. Raise `timeout_s` on that tool. |
| A check takes longer than its `timeout_s` | It is inconclusive: the result isn't blamed. Support is at most `partial`. |
| A check's script crashes | Any exit other than 0 or 2 is a **failure** with the crash as feedback. Catch errors and exit 2 when the check couldn't run. |
| The model never calls the finish tool | The run ends `exhausted`. With no result at all, `support` is null and nothing lands. |
| The model keeps sending a result that fails | After `max_attempts` failures the run stops retrying and reports the last result as `rejected`. |
| The landing step fails (a non-zero exit) | The result is kept in the run's record, `landed` is empty, and `reason` says `landing the result failed: …` with your script's output. Landing is not retried: land the recorded result by hand, or fix the script and run the task again. |
| The run is interrupted | Run it again with the same `--run-id` to resume from its journal. Steps already taken are not repeated, and neither is landing. |
| Two runs at once | They are independent. Only your tools and landing step can collide. |
| A tool or check needs the network | Your spec's commands are not sandboxed, so they have it. The *model's* shell commands are sandboxed and don't. |
| The kit changed while an agent session was open | The session keeps the kit it started with. Restart the agent. |
| `hooks` or `[policy]` refuse a tool call | The model sees the refusal and its reason. Use `--no-hooks` to run a kit without the project's rules. |
| The kit needs a Python package | The scripts run with whatever `python3` is on PATH. Say so in the kit's README, or call a project script that sets up its own environment (`uv run …`). |
| Windows | Commands run through `sh`. Use Git Bash or WSL, or write commands that work in both. |
