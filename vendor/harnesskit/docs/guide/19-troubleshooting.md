# 19 · Troubleshooting

Start with `npx harnesskit doctor`. It checks the config, each agent's files, the launcher, the sandbox, the models and their keys, memory, skills and web search, and says what's wrong.

## Install

| Symptom | Fix |
|---|---|
| `npx harnesskit` runs a different program | `@hkkit/cli` isn't installed in this folder, so npx fetched the unrelated package named `harnesskit`. Run `npm i -D @hkkit/cli`, or use `npx @hkkit/cli …` / `npx --no-install harnesskit …`. |
| `the engine for <platform> is not installed` | The platform package was skipped. Reinstall without `--omit=optional` / `--no-optional`. Don't share `node_modules` between operating systems. |
| `there is no prebuilt engine for <platform>` | Build from source and set `HARNESSKIT_BIN`. See [Install](01-install.md#build-from-source). |
| Linux: `GLIBC_2.28 not found`, or nothing runs on Alpine | The prebuilt engine needs glibc 2.28 or newer. Build from source. |
| `init --starter-skills`: `the starter skills were not found next to this binary` | Upgrade to a release that ships them, or set `HARNESSKIT_STARTER_SKILLS` to a folder of skills (the repository's `skills/`). |

## Agents

| Symptom | Fix |
|---|---|
| Claude Code doesn't show the `harnesskit` server | Run `/mcp` in Claude Code. Check that `.mcp.json` exists and that `.claude/settings.json` lists `harnesskit` under `enabledMcpjsonServers`. Run `harnesskit sync`. |
| Codex ignores `.codex/` | Codex loads project config only in trusted folders. Trust the folder, then check with `/hooks`. |
| Cursor doesn't use the server | Enable `harnesskit` in Settings → MCP. |
| The server fails to start: `npx: command not found`, or `uv` missing | The launcher in the agent's config doesn't match how the project installs HarnessKit. Run `harnesskit init --launcher "<command>"` (or reinstall, then `harnesskit sync`). See [the launcher](01-install.md#how-agents-start-it-the-launcher). |
| An edit is refused: `… is protected in harnesskit.toml` | The path matches `[policy] protect`. That's working as intended. Change the config yourself if the path should be editable. |
| `pushing is not allowed; a person pushes` | `[policy] no_bypass` refuses `git push`, `--force`, history rewrites and hook skipping. Push yourself, or set `no_bypass = false`. |
| An agent can't change `harnesskit.toml` or `.mcp.json` | `[policy] config_guard`. Agents may not change their own guard rails. Edit those files yourself. |
| `Heads up: <file> is also being changed by another agent` / `<file> is being changed by another agent` | Another session edited it within `lease_minutes`. With `claims = "warn"` (the first message) the edit goes through and the agent keeps both changes. With `block` (the second), wait, or free it with `harnesskit board release <file>`. |
| The hook adds a delay to every tool call | Each native hook call starts `harnesskit` (via `npx`, `uv run` or the binary). If `npx` is slow on your machine, `init --launcher "$(npm root)/.bin/harnesskit"` calls the binary directly. |

## Runs

| Symptom | Fix |
|---|---|
| `no model: give one (--model provider:model) or set [harness] model` | Pass `--model`, set `[harness] model`, or use `--agent claude-code` for the ladder. |
| `anthropic models need ANTHROPIC_API_KEY (or ANTHROPIC_AUTH_TOKEN)` | Export the key, or use the ladder (`--agent claude-code`), which uses your Claude Code login. |
| `unknown endpoint "…"` | `openai-compatible:<endpoint>/<model>` takes one of: `vllm`, `ollama`, `lmstudio`, `openrouter`, `groq`, `together`, `deepseek`, `modal`, `kaggle`, `env`. For any other server, use `env` with `HK_OPENAI_BASE_URL`. |
| The ladder fails to start Claude Code | Check that `claude` runs and is signed in (`claude -p "hi"`). Set `HARNESSKIT_CLAUDE` if it isn't on your PATH. |
| `doctor` says `Commands run without isolation` | No OS sandbox here: Windows, a container without namespaces, or Linux without `bwrap` (install `bubblewrap`). `auto` runs without one and says so. Set `sandbox = "os"` to refuse to run instead. |
| The model's commands can't reach the network | That's the sandbox: no outbound network. Use a spec tool (not sandboxed) for what needs the network, or set `sandbox = "none"` if you accept the risk. |
| `The tests … did not finish within 3 minutes` | The suite is slow. The baseline then runs in the background, and the model is told to run only the tests near its change. Add a quick `./test` script to choose what runs. |
| `solve` uses the wrong test command | Add an executable `test` or `scripts/test` script with a `#!` line. It wins over detection. |
| `the corpus at … has no passages`, or `corpus …: No such file` | `answer` reads `.harnesskit/corpus.json` in the workspace (note: `.harnesskit`), or `--corpus FILE`. The format is a JSON list of `{url, title, text}`. |
| `no .csv or SQLite files found in …` | `analyze` reads files directly in the workspace, not in subfolders. Point `--workspace` at the folder. |
| A spec's checks are all "inconclusive" | The check commands can't be found or exit 2. Refer to scripts as `"$HK_SPEC_DIR/script.py"`, and check them by hand: `echo '{…}' \| python3 check.py; echo $?`. |
| `run … is already running in another process` | Another process holds that run id. Wait for it, or use a new `--run-id`. |
| `the working tree has uncommitted changes` (team) | Commit or stash first. Merges happen in your working tree. |
| `runs replay` says the run diverged | The code, kit, hooks or config now behave differently from when the run was recorded. That's the point of replay. Compare the journal to find what changed. |

## Your own kits

| Symptom | Fix |
|---|---|
| `harnesskit build`: `the builder needs a model` | Sign in to Claude Code so it can use your login, or pass `--model provider:model`, or set `[harness] model`. |
| `build` exits with code 3 and lists questions | Nobody was at a terminal to answer. Run `harnesskit build` at a terminal, or `harnesskit build --answers answers.json`. See [When nobody can answer](11-build-a-kit.md#when-nobody-can-answer). |
| `build`: `there is no question …` | A key in your answers file isn't one of the open questions' ids. The message lists them. |
| `build` asks things you already answered | It doesn't, for the same need: answers are kept in `.harness/build/interview.json`. A different need starts a new interview. `--fresh` starts over on purpose. |
| The builder stopped before the kit passed | Your answers are kept. Run `harnesskit build` again; raise `--max-steps`; or finish by hand with `kit check` telling you what's left. |
| `kit check`: `unknown field …` | A typo in the spec. Unknown fields are errors. |
| `kit check`: `expected inconclusive, got fail (Traceback …)` | The check crashed. Catch the error and exit 2: a crash counts against the result. |
| `kit check`: `not run. Landing cannot be undone …` | The kit is `irreversible` and its landing script never reads `HK_DRY_RUN`. Make it skip the real action when `HK_DRY_RUN=1`. |
| `kit check` passes, real runs end `partial` | A check is inconclusive in real use: its script can't find its data from the real workspace. Commands run in the workspace root, so read data relative to it, or from `$HK_SPEC_DIR`. |
| A kit's result is `rejected` and it still landed | By design: a run always reports its result. Test `support` in the landing step and decide what to do with a result the checks didn't pass. See [Reading the result](13-use-your-kit.md#reading-the-result). |
| The agent doesn't see the kit's tools | Set `[harness] default` to the spec and run `harnesskit sync`, or add a second MCP server with `--harness`. Restart the agent. |

More in [Test a kit](12-test-a-kit.md#what-the-report-says-and-what-to-do) and [Use your kit](13-use-your-kit.md#edge-cases).

## Memory and skills

| Symptom | Fix |
|---|---|
| Agents don't seem to remember anything | Notes stay **proposed** until a second run confirms them or you accept them: run `harnesskit memory review`. Or set `[memory] trust_verified = true`. Check that `mode = "shared"`. |
| A wrong note keeps coming back | `harnesskit memory reject <id>` or `memory forget <id>`. |
| A skill never gets picked | Its `description` doesn't use the words tasks use. Rewrite it ("Use when …"), run `harnesskit skills lint`, then `sync`. `skills report` shows whether runs saw it. |
| Edits to a skill in `.claude/skills/` get overwritten | Compiled copies are rewritten by `sync`. Edit the original in `.harness/skills/`. |

## Reporting a bug

If HarnessKit itself fails, it prints `harnesskit <version>: internal error at <file:line>: …` and asks for a report. Run the command again with `RUST_BACKTRACE=1` and include:
- the output;
- `harnesskit --version`;
- `harnesskit doctor`;
- your OS.

Report it at [github.com/Talos-protocol/harnesskit/issues](https://github.com/Talos-protocol/harnesskit/issues). Never paste API keys: HarnessKit redacts them from what models see, but not from what you copy.
