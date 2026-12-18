# 16 · Configuration reference

Everything is in one file, `harnesskit.toml`, at the project root. Every entry point reads it:
- the command line;
- the agents' MCP servers and native hooks;
- Python, TypeScript and CI.

`init` writes a commented starting point, and every setting has a default, so an empty file (or none) works.

- **Unknown keys are errors.** A typo stops with a message instead of being ignored. `harnesskit doctor` reports config errors.
- **The project root** is the nearest folder upward with a `harnesskit.toml`, else the git root. Override it with `--project <folder>` on any command.
- After editing, run `harnesskit sync` so the connected agents pick up the changes.

## `[harness]`

| Key | Default | Meaning |
|---|---|---|
| `default` | `"solve"` | The kit used when none is named: `solve`, `locate`, `answer`, `analyze`, `bare`, `team`, or a spec file path such as `.harness/kits/refunds/kit.json` (see [Use your kit](13-use-your-kit.md#in-your-agent-every-session)). |
| `model` | none | The model for `harnesskit run` (embedded), `team` and code, as `provider:model`. See [Models](05-models.md). |
| `advisor` | none | A stronger model consulted when a run is stuck. |
| `plan` | `false` | The advisor writes a plan before the first step. |
| `review` | `false` | The advisor reviews a result before it's accepted. |
| `sandbox` | `"auto"` | Isolation for the model's commands: `auto` (the OS sandbox when available, else none, and it says so), `os` (the sandbox, or refuse to start), `none`. |
| `max_steps` | per kit | Step limit for a run. |
| `profile` | none | A table of model profile overrides (`context_window`, `temperature`, …). |

**The sandbox:**
- **macOS** (`sandbox-exec`): no network, and writes only inside the workspace and temp folders.
- **Linux** (`bwrap`, from the `bubblewrap` package): no network, and the file system is read-only except the workspace and a private `/tmp`.
- **Windows**, or when the tool is missing or blocked (some containers): none.

The sandbox covers the commands the model runs (`shell`, test runs of its code). Your own spec commands and hooks are not sandboxed.

## `[memory]`

| Key | Default | Meaning |
|---|---|---|
| `mode` | `"shared"` | `shared` (one store for the project), `run` (within a run only), `off`. |
| `path` | `".harness/memory"` | Where the store and the board live, relative to the project. Point several projects at one folder to share. |
| `recall` | `6` | Items recalled at the start of a run. |
| `trust_verified` | `false` | Notes from verified runs become active at once, instead of waiting for a second run or a person. |

## `[skills]`

| Key | Default | Meaning |
|---|---|---|
| `paths` | `[".harness/skills"]` | Folders of `<skill>/SKILL.md` (or `<kit>/<skill>/SKILL.md`). |
| `top_k` | `3` | Skills placed in the brief per task. The rest stay readable with `skill_read`. |
| `compile` | `true` | Write the skills into each connected agent's own skills folder on `sync`. |

## `[policy]`

| Key | Default | Meaning |
|---|---|---|
| `protect` | `[]` (`init` writes `[".env", ".env.*"]`) | Globs no agent may change. |
| `no_bypass` | `true` | Refuse `--no-verify`, hook-skipping variables, `git push`, `--force`, history rewrites, `git reset --hard`, writes in `.git/`. |
| `config_guard` | `true` | Refuse changes to HarnessKit's and the agents' configuration while an agent works. |
| `redact_secrets` | `true` | Redact secrets from what models see. |
| `claims` | `"warn"` | When an agent edits a file another holds: `warn`, `block` or `off`. |
| `lease_minutes` | `20` | How long an edit holds a file (renewed on each edit). |

Details: [Hooks and policy](09-hooks-and-policy.md).

## `[[hooks]]`

Repeat the table for each hook.

| Key | Default | Meaning |
|---|---|---|
| `event` | required | One event or a list: `run_start`, `before_model`, `after_model`, `before_tool`, `after_tool`, `before_submit`, `after_check`, `on_stuck`, `run_end`. |
| `command` | required | The command. It gets JSON on stdin and answers with JSON, nothing, or exit 2. |
| `tools` | all | Only for these tools (`before_tool` / `after_tool`). |
| `harness` | all | Only for these kits. |
| `timeout_ms` | `10000` | Time limit. |
| `on_error` | `"allow"` | `allow`: a failing hook is skipped. `deny`: its failure refuses the call. |
| `id` | the file name | A name for logs. |

## `[models]`

The model ladder and its conductor. Details: [Models](05-models.md#settings).

| Key | Default | Meaning |
|---|---|---|
| `ladder` | `["haiku", "sonnet", "opus"]` | Tiers, cheapest first, each with an optional `@effort` (`low` … `max`). |
| `verifier` | `"sonnet"` | Reviews unproven results. `""` for none. |
| `handoff` | `"keep"` | `keep`: a stronger model continues from earlier changes. `reset`: it starts over. |
| `route` | `true` | Start at the tier similar earlier tasks needed. |
| `escalation` | `"auto"` | In an agent's session: `auto`, `tool` or `off`. |
| `claude` | `"claude"` | The Claude Code command. |
| `learn` | `true` | Use the conductor. |
| `value` | `1.0` | What a right result is worth to you, in dollars. |
| `judges` | `["agree", "review"]` | Checks the conductor may use. |
| `audit` | `0.1` | Share of accepted results sent up anyway. |
| `lessons` | `true` | Stronger models leave lessons. |
| `minute` | `0.0` | What a minute of waiting is worth, in dollars. |
| `consult` | `""` | The model `consult` asks (default: the ladder's top tier). |
| `consults` | `2` | Consults per run. |
| `retry` | `true` | One retry with advice before moving up. |
| `tier_tools` | `"harness"` | `harness`: only the harness's tools. `all`: Claude Code's own too. |

## `[web]`

| Key | Default | Meaning |
|---|---|---|
| `provider` | none | `brave`, `tavily`, `exa` or `searxng`. Adds `web_search` and `web_fetch` to every kit. |
| `url` | none | SearXNG's base URL. |

Keys come from the environment: `BRAVE_API_KEY`, `TAVILY_API_KEY` or `EXA_API_KEY`. Pages are marked as untrusted, so the model quotes them and doesn't follow instructions found in them.

## `[team]`

| Key | Default | Meaning |
|---|---|---|
| `parallel` | `2` | Tasks at once. |
| `check` | detected tests | The command that must pass after each merge. |
| `planner` | advisor, else model | The planner's model (embedded). |

## `[agents]`

| Key | Meaning |
|---|---|
| `installed` | The agents `init` connected. Maintained by `init` and `uninstall`. |

## Environment variables

| Variable | Meaning |
|---|---|
| `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` | Anthropic models (embedded) |
| `OLLAMA_BASE_URL`, `VLLM_BASE_URL`, `VLLM_API_KEY`, `OPENROUTER_API_KEY`, `GROQ_API_KEY`, `TOGETHER_API_KEY`, `DEEPSEEK_API_KEY`, `MODAL_LLM_URL`, `MODAL_LLM_API_KEY`, `MODEL_PROXY_URL`, `MODEL_PROXY_API_KEY`, `HK_OPENAI_BASE_URL`, `HK_OPENAI_API_KEY` | OpenAI-compatible endpoints ([table](05-models.md#openai-compatible-endpoints)) |
| `BRAVE_API_KEY`, `TAVILY_API_KEY`, `EXA_API_KEY` | Web search |
| `GITHUB_TOKEN` or `GH_TOKEN` | `run --issue` when the `gh` command isn't installed and signed in |
| `HARNESSKIT_CLAUDE`, `HARNESSKIT_CLAUDE_ARGS` | The Claude Code command and extra arguments for the ladder |
| `HARNESSKIT_BIN` | Use this engine binary instead of the packaged one (npm and Python wrappers) |
| `HARNESSKIT_LAUNCHER` | How agents start `harnesskit` (set by the wrappers; see [Install](01-install.md#how-agents-start-it-the-launcher)) |
| `HARNESSKIT_STARTER_SKILLS` | Where `init --starter-skills` copies from |
| `HK_AGENT_OWNER` | This agent's name on the board |
| `HK_ASK` | Who answers the builder's questions: `terminal`, `stdin` (one answer per line), `host` (an agent relays them) or `nobody` (they are recorded as open). Default: worked out from where it runs. |
| `HK_HARNESS_TRANSPORT` | `native` or `process` for the Python and TypeScript clients |
| `RUST_BACKTRACE=1` | A backtrace with an internal error report |

Set by HarnessKit for your commands:
- `HK_ROOT` and `HK_SPEC_DIR` for spec commands;
- `HK_ARGS` for spec tools;
- `HK_DRY_RUN=1` for every spec command while `kit check` tries a kit: act on nothing real;
- `HK_EVENT`, `HK_RUN_ID` and `HK_ROOT` for hooks;
- `HK_ESCALATED` for ladder tiers.

## What lives where

```
harnesskit.toml            the config (in git)
.harness/skills/           the project's skills (in git)
.harness/hooks/            hook scripts (in git)
.harness/kits/<name>/      your own kits: spec, scripts, samples (in git)
.harness/build/            a kit interview in progress (ignored)
.harness/memory/           shared memory and the board (ignored)
.harness/runs/<id>/        each run's journal, launch, result (ignored)
.harness/ladders/          ladder records (ignored)
.harness/team/, .harness/worktrees/   teams (ignored)
.harness/index/, .harness/tmp/        caches (ignored)
```

`init` adds the ignored folders to `.gitignore`.
