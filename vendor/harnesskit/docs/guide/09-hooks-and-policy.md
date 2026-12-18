# 9 · Hooks and policy

The **policy** is a set of rules every agent follows in the project. Some are built in, and you can add protected paths. **Hooks** are your own code that runs at fixed points of a run. A hook can:
- refuse a tool call;
- rewrite its input;
- redact its output;
- add context for the model;
- stop the run.

Both apply everywhere:
- in HarnessKit's own tools;
- in embedded runs;
- in Python and TypeScript;
- inside each connected agent's *own* edit and shell tools, through the native hook (`harnesskit hook`).

## The built-in policy

```toml
[policy]
protect = [".env", ".env.*", "migrations/**"]   # globs no agent may change
no_bypass = true          # refuse commands that skip hooks or checks, push, or rewrite history
config_guard = true       # refuse changes to HarnessKit's and the agents' configuration while an agent works
redact_secrets = true     # redact secrets from what models see
claims = "warn"           # another agent's file: warn | block | off (see Memory and the board)
lease_minutes = 20
```

| Rule | What it refuses or changes |
|---|---|
| `protect` | Edits to matching paths: through `fs_edit`/`fs_write`, through the agent's own Edit/Write, and through shell commands that write to them (`echo KEY=1 >> .env`, `sed -i`, redirections, `tee`, `cp`, `mv`…). `init` starts you with `.env` and `.env.*`. |
| `no_bypass` | `--no-verify`, environment variables that skip git hooks (`HUSKY=0`, `SKIP=…`, `SKIP_*`, `LEFTHOOK=0`…), any `git push` ("a person pushes"), `--force`, `git rebase`, `filter-branch`/`filter-repo`, `git reset --hard`, and writes inside `.git/`. |
| `config_guard` | Changes to `harnesskit.toml`, `.harness/hooks`, `.harness/memory`, `.harness/runs`, `.mcp.json`, `.claude/settings*.json`, `.codex/`, `.cursor/`, `.agents/` configs, `.github/mcp.json` and `.github/hooks/`, `.devin/`, `.gemini/settings.json`. An agent can't switch its own guard rails off. |
| `redact_secrets` | Known key formats, and the values of secret-looking environment variables, are replaced in tool output before the model sees it. |

Shell commands are parsed, not pattern-matched: quotes, `;`/`&&`/`|`, redirections, `sh -c "…"`, and wrappers like `sudo` and `env`. So `sudo env SKIP_LINT=1 make` is caught.

A refused call doesn't run, and the model gets the reason as the tool's result, so it can take another route.

To run without the project's hooks and policy, for example to debug a hook, use `harnesskit run --no-hooks`. From code, pass `hooks=False` (Python) or `projectHooks: false` (TypeScript).

## Your own hooks

### Events

| Event | When | Payload | A hook may |
|---|---|---|---|
| `run_start` | before the first model call | `task`, `harness`, `model` | add `context` to the brief; `stop` |
| `before_model` | before each model call | `step`, `tokens` | add `context` to this step only; `stop` |
| `after_model` | after each model call | `step`, `text`, `calls` | `stop` |
| `before_tool` | before a tool runs | `tool`, `input`, `read_only` | `deny` (the reason becomes the result); rewrite `input`; add `context` |
| `after_tool` | after a tool runs | `tool`, `input`, `output`, `is_error` | replace `output` (e.g. redaction); add `context` |
| `before_submit` | before a result is checked | `submission`, `attempt` | `deny` (feedback; no attempt used); rewrite the submission |
| `after_check` | after the checks | `submission`, `attempt`, `support`, `hard`, `soft` | add `context` to the feedback; `stop` |
| `on_stuck` | when the run is stuck | `step`, `error_streak`, `repeats` | add `context` to the nudge |
| `run_end` | at the end | `outcome`, `support`, `reason`, `submission`, `landed` | observe only |

How hooks combine:
- They run in order: the built-in policy, then claims, then your command hooks, then hooks from Python or TypeScript.
- The first `deny` or `stop` ends the chain.
- A rewritten input is what the next hook sees.
- Contexts are joined.

Every hook decision is recorded in the run's journal, so a replay gives the same answers without running your hooks again.

### Command hooks, in any language

Declare them in `harnesskit.toml`, and keep the scripts in `.harness/hooks/` (which goes in git):

```toml
[[hooks]]
event = "before_tool"                  # one event, or a list: ["before_tool", "after_tool"]
tools = ["shell"]                      # only for these tools (before_tool / after_tool)
command = ".harness/hooks/no-deploys.sh"
# harness = ["solve"]                  # only for these kits
# timeout_ms = 10000                   # default 10 s
# on_error = "allow"                   # allow (default: a failing hook is skipped) | deny (fail closed)
# id = "no-deploys"                    # a name for logs (default: the file name)
```

The command gets the event as JSON on stdin:

```json
{ "event": "before_tool", "payload": { "tool": "shell", "input": { "command": "kubectl apply -f prod.yaml" }, "read_only": false },
  "harness": "solve", "run_id": "…", "root": "/path/to/project" }
```

It also gets `HK_EVENT`, `HK_RUN_ID` and `HK_ROOT` in its environment. It answers in one of three ways:
- **Nothing on stdout, exit 0**: no decision.
- **JSON on stdout**: `{"deny": "why"}`, `{"input": {…}}`, `{"output": "…"}`, `{"context": "…"}` or `{"stop": "why"}`.
- **Exit 2**: deny, with the reason on stderr. This is the same convention Claude Code's hooks use.

Any other exit, or a timeout, counts as the hook failing. It is skipped, unless `on_error = "deny"`.

```sh
#!/bin/sh
# .harness/hooks/no-deploys.sh: deploys go through CI
if grep -q '"kubectl\|"helm\|terraform apply'; then
  echo '{"deny": "Deploys go through CI, not from an agent."}'
fi
```

```sh
chmod +x .harness/hooks/no-deploys.sh
npx harnesskit sync        # agents pick the hook up in their native tools too
```

### Hooks in Python or TypeScript

When you run a kit from code, register functions. They run after the project's own hooks.

```python
@h.hook("before_tool", tools=["data_sql"])
def paid_only(call, event):
    if "status" not in call["input"]["query"]:
        return {"deny": "Totals must filter on status."}
```

```ts
h.hook("before_tool", ({ input }) => (String(input.command).includes("kubectl") ? { deny: "Deploys go through CI." } : undefined), { tools: ["shell"] });
```

A hook function can return:
- nothing, for no decision;
- a string, to refuse with that reason (for `after_tool`: the replacement output);
- an object or dict with `deny`, `feedback`, `input`, `output`, `context` or `stop`.

A hook that raises is skipped, unless it is registered with `fail_closed=True` (Python) or `{ failClosed: true }` (TypeScript). See [From code](15-from-code.md).

## Inside the agents' own tools

`init --agent …` registers `harnesskit hook --host <agent> --event pre-tool` as a native hook. When the agent uses its own tool:
1. The hook maps the call to HarnessKit's terms:
   - Claude Code's `Edit` becomes `fs_edit` on that path, and `Bash` becomes `shell`;
   - Codex's `apply_patch` becomes one `fs_edit` per file.
2. It runs the same `before_tool` hooks: the policy, claims and your command hooks.
3. It answers in the agent's own format, for example Claude Code's `permissionDecision` or Codex's exit 2.

If the hook itself errors, the agent's action goes ahead. A broken HarnessKit never locks you out of your own agent.

The other native events:
- `session-start` and `prompt` add memory and board context, for Claude Code and Codex;
- `session-end` releases the session's claims.
