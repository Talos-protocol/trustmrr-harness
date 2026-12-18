# 6 · Teams

`harnesskit team` splits a change that is too big for one run across several agents, then merges their work safely.

```bash
npx harnesskit team --agent claude-code --task "store money as integer cents everywhere"
```

## What happens

1. **Plan.** A planner looks at the code (read-only) and writes a plan. Each task in it has:
   - an id;
   - what to do;
   - the files it owns;
   - the tasks it depends on;
   - optionally, its own model.

   The plan is checked: unique ids, no task depending on itself, dependencies that exist, no cycles.
2. **Run in waves.** A task starts once the tasks it depends on are merged. Up to `parallel` tasks (default 2) run at once, and two tasks whose files overlap never run at the same time. Each task runs:
   - in its own git worktree (`.harness/worktrees/<team>/…`);
   - on its own branch (`hk/<team>/<task>`), made from your current branch;
   - with the `solve` kit, unless the plan names another;
   - on the project's shared memory and board, holding its own files.
3. **Merge in order.** A merge queue merges finished tasks into your current branch in plan order. The project's check runs after each merge:
   - a merge stays only if the check passes, or fails only on things that were already failing (other tasks may still be on their way);
   - a merge that breaks the check is undone;
   - a merge that conflicts is retried once, on top of the new state.
4. **Report.** On stdout, a JSON report with every task's status, and on stderr a summary line. Merged branches are deleted. Branches that didn't merge are kept for you to inspect.

**Nothing is pushed.** Everything happens in your local repository.

## Before you start

- **Commit or stash your changes.** The working tree must be clean, because merges happen in it. Otherwise `team` stops with `the working tree has uncommitted changes (…); commit or stash them first`. Changes under `.harness/` and to `harnesskit.toml` don't count.
- **Have a check.** By default it's the project's detected test command (see [solve](04-kits.md#solve-change-code-and-prove-it)). Set one with `--check "make test"` or `[team] check`. Without a check, merges are only checked for conflicts.

## Two ways to run it

**On the ladder** (`--agent claude-code`), with your Claude Code login:
- the planner runs on the ladder's top tier (Opus by default);
- each task climbs the ladder from its cheapest tier in its worktree.

**Embedded** (`--model`), with any model:

```bash
npx harnesskit team --model anthropic:claude-sonnet-5-5 --planner anthropic:claude-opus-5-5 \
  --task "store money as integer cents everywhere" --parallel 3 --check "pytest -q"
```

The planner model is `--planner`, else `[team] planner`, else the advisor, else the main model.

## See the plan first

```bash
npx harnesskit team --agent claude-code --task "…" --dry-run      # plan only: prints it, changes nothing
```

## Write the plan yourself

Give a plan file instead of a task, and no planner runs:

```json
{
  "goal": "Store money as integer cents",
  "tasks": [
    { "id": "model", "title": "Money type", "task": "Add a Money type that stores integer cents, with parse() and format().",
      "files": ["src/money.py", "tests/test_money.py"] },
    { "id": "cart", "task": "Use Money in the cart totals.", "files": ["src/cart.py"], "depends_on": ["model"] },
    { "id": "invoice", "task": "Use Money in invoices.", "files": ["src/invoice/**"], "depends_on": ["model"],
      "model": "anthropic:claude-haiku-5-5" }
  ]
}
```

```bash
npx harnesskit team --plan plan.json --model anthropic:claude-sonnet-5-5
```

| Field | Required | Meaning |
|---|---|---|
| `goal` | no | The overall change. |
| `tasks[].id` | yes | Letters, digits, `-` and `_`. Must be unique. |
| `tasks[].task` | yes | What the agent is told to do. |
| `tasks[].title` | no | A short name for the report. |
| `tasks[].files` | no | Paths or globs this task owns and may change. |
| `tasks[].depends_on` | no | Ids of tasks that must be merged first. |
| `tasks[].model` | no | A model for this task: put a mechanical task on a cheap model and a design decision on a strong one. |
| `tasks[].harness` | no | A kit for this task (default `solve`). |

## Options

| Flag | Config | Default | Meaning |
|---|---|---|---|
| `--task` / `--plan` | n/a | n/a | The change, or a ready plan |
| `--agent claude-code` | n/a | n/a | Use the ladder through Claude Code |
| `--model` | `[harness] model` | n/a | Model for the tasks (embedded) |
| `--planner` | `[team] planner` | advisor, else model | Model for the planner (embedded) |
| `--advisor` | `[harness] advisor` | n/a | Consulted when a task is stuck |
| `--parallel` | `[team] parallel` | `2` | Tasks at once |
| `--check` | `[team] check` | detected tests | Must pass after each merge |
| `--sandbox` | `[harness] sandbox` | `auto` | Isolation for the tasks' commands |
| `--max-steps` | `[harness] max_steps` | per kit | Step limit per task |
| `--dry-run` | n/a | n/a | Plan only |

`harnesskit run --harness team --task "…"` is the same as `harnesskit team --task "…"`.

## Watching it

While a team runs, `npx harnesskit board` shows which task holds which files and what each has posted. After it finishes:
- each task's run is in `npx harnesskit runs`;
- the team's own record, including its `plan.json`, is in `.harness/team/<team-id>/`.
