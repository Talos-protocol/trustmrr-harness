# 18 · Runs and replay

Every run is recorded in the project, so you can see what an agent did, why it was accepted, and reproduce it exactly.

## What's recorded

Each run has a folder, `.harness/runs/<run-id>/` (git ignores it):

| File | Contents |
|---|---|
| `journal.jsonl` | Every event in order: model calls and replies, tool calls and results, hook decisions, checks, the submission, landing. |
| `launch.json` | How the run was started: kit, model, options. This is what replay re-runs. |
| `result.json` | The final result: outcome, support, submission, landed, usage. |
| `case.json` | What the landing step returned, when the result landed. |
| `requests/` | With `--trace`: every request sent to the model, exactly as sent. |
| `journal.lock` | Held while the run is active. A second process can't run the same run id at once. |

Ladder runs also keep each attempt and the conductor's decisions in `.harness/ladders/`.

## Looking at runs

```bash
npx harnesskit runs                 # newest first: run, kit, model, outcome, support, steps, tokens
npx harnesskit runs --week --json   # the last 7 days, as JSON
npx harnesskit runs show <id>       # the result and the last events
```

The `runs` table looks like this:

```
run                                harness  model                              outcome    support     steps    tokens
demo1                              solve    scripted:script.json               finished   verified        2 240
```

**Outcome** says how the run ended:
- `finished`: it produced a result;
- `exhausted`: out of steps or attempts;
- `stopped`: a hook stopped it;
- `refused`: the model refused;
- `error`: something failed, such as the model API or the setup;
- `env_done`: the environment ended it.

**Support** says how well the result is backed:
- `verified`: proved, by tests that now pass or a `proof` check;
- `partial`: some evidence, or a soft check still failing;
- `unverified`: nothing objective either way;
- `rejected`: a hard check still fails.

## Replay

```bash
npx harnesskit runs replay <id>
```

Replay copies the run's journal and re-runs its recorded launch with a model that fails if it's ever called. Every model reply, tool result and hook decision comes from the journal. So either:
- it reproduces the same result: `same result`, exit 0;
- or it tells you the run **diverged**: something in the code, kit or config now behaves differently from when the run was recorded. Exit 1.

Uses:
- **Check a change to a kit, hook or check** against real past runs, at no model cost.
- **Debug a surprising result.** The journal shows exactly which check or hook decided. Start a run with `--trace` to also keep every model request.
- **Audit.** Show that a recorded result follows from the recorded evidence.

For a **ladder**, `runs replay <ladder-id>` re-derives each of the conductor's decisions from the experience record as it stood at the time. It shows why each tier started, why each result was accepted, checked or sent up, and flags any decision that would come out differently today.

## Resuming

Runs are durable. If a run is interrupted (a crash, Ctrl-C, a closed laptop), start it again with the same id:

```bash
npx harnesskit run --run-id <id> --task "…"     # same task and options
```

Work that already completed is answered from the journal, and the run continues from where it stopped. The result says `"resumed": true`.

## Tokens and cost

`usage` and `usage_by_model` in each result give the input and output tokens per model. Ladder results also give `cost_usd` per attempt and in total: the list-price equivalent, including reviews and second runs. `harnesskit models` shows cost per kind of task.
