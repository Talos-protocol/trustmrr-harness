# 3 · Agents

Connect the coding agents you already use, and each one works inside the harness. The agent keeps its own model and loop. HarnessKit adds:
- the brief;
- the checks;
- shared memory and the live board;
- the policy, inside the agent's own edit and shell tools.

```bash
npx harnesskit init --agent claude-code --agent codex      # name as many as you use
```

## What each agent gets

| Agent | `--agent` | MCP server | Native hooks | Skills compiled to | One-time step |
|---|---|---|---|---|---|
| Claude Code | `claude-code` | `.mcp.json` | `.claude/settings.json` | `.claude/skills/` | None: the server is enabled for you. Check it with `/mcp`. |
| OpenAI Codex | `codex` | `.codex/config.toml` | `.codex/hooks.json` | `.agents/skills/` | Codex loads `.codex/` only in trusted projects. Trust the folder, then check with `/hooks`. |
| Cursor | `cursor` | `.cursor/mcp.json` | `.cursor/hooks.json` | `.agents/skills/` | Enable the `harnesskit` server in Settings → MCP. |
| GitHub Copilot | `copilot` | `.github/mcp.json` | `.github/hooks/harnesskit.json` | `.agents/skills/` | None |
| Antigravity | `antigravity` | `.agents/mcp_config.json` | `.agents/hooks.json` | `.agents/skills/` | None. Its edit tools have varying names, so the hook sees every tool. |
| Devin / Windsurf | `devin` | `.devin/mcp_config.json` | `.devin/hooks.v1.json` | `.agents/skills/` | None. Devin also reads Claude Code's hook file, so with both connected the hook answers twice (same answer). |

**How well tested.** Claude Code and Codex have run live against the engine: every benchmark result was measured through Claude Code. The installers for Cursor, Copilot, Antigravity and Devin are tested for the files they write and remove, but those agents haven't been run live yet.

`init` and `uninstall` merge with what is already in these files. Your other MCP servers and hooks stay untouched, and `uninstall` deletes a file only if HarnessKit's entry was the only thing in it.

## What happens in a session

**When the session starts** (Claude Code and Codex), the `session-start` hook adds a short context:
- what shared memory knows about the project;
- who else is working here now, and what they hold on the board.

**On each prompt**, the `prompt` hook recalls the memory relevant to what you typed.

**When the agent calls `hk_start`** with the task (its server instructions tell it to start there), it gets:
- the kit's brief: the code or data that matters, the tests' current state, or the documents;
- the project skills chosen for this task;
- recalled memory, the board, and how to finish.

**While it works**, it can use the server's tools:

| Tool | What it does |
|---|---|
| `fs_list`, `fs_search`, `fs_view` | browse and search the workspace |
| `code_locate`, `code_symbol` | find the files and definitions a description is about; show a definition by name |
| `fs_edit`, `fs_write` | checked edits (policy, protected paths, claims) |
| `shell` | a sandboxed shell: no network, writes only inside the project, 120-second default timeout |
| `memory_search`, `memory_note`, `memory_feedback` | shared memory: search, propose a note, say whether a recalled note helped |
| `board_claim`, `board_release`, `board_post`, `board_read` | the live board: hold files or tasks, post findings, decisions, questions or status, see others |
| `skill_read` | read a project skill that wasn't put in the brief (when the project has skills) |
| `artifact_read` | read a long tool result that was shortened out of the conversation |
| `submit` (`report` in `locate`, `answer` in `answer` and `analyze`, `plan` in `plan`) | finish: the harness checks the result, then accepts it or says what to fix |
| `consult` | ask a stronger model for advice in a few lines; the session keeps the task |
| `escalate` | hand the task to the next model on the ladder |

The tool list depends on the kit:
- `locate` and `plan` have no editing tools or shell;
- `answer` has `search`, `related` and `read` over the documents in place of the file tools;
- `analyze` has `data_tables`, `data_profile` and `data_sql`;
- `bare` has the plain file and shell tools, and no finish tool or checks.

See [The kits](04-kits.md).

**Its own tools are covered too.** The `pre-tool` native hook maps the agent's own edits and shell commands to HarnessKit's terms and applies the same policy, answering in the agent's own format:
- Claude Code's `Edit`/`Write`/`MultiEdit`/`NotebookEdit`/`Bash`;
- Codex's `apply_patch` and `shell`;
- Cursor's and Copilot's equivalents.

A protected path stays protected whichever tool the agent uses.

**When the session ends**, the `session-end` hook releases the files the session held on the board.

The hook never blocks the agent on its own errors. If HarnessKit itself fails, the agent's action goes ahead.

## When the result is rejected: escalation

In an agent's own session, `[models] escalation` decides what happens when the harness rejects a result:

| Value | Behaviour |
|---|---|
| `auto` (default) | A rejected result is handed up the ladder automatically. The next model runs as a Claude Code session in the same folder, continuing from the changes so far. |
| `tool` | Only when the agent calls `escalate`. |
| `off` | Never. The agent keeps the task and fixes it itself. |

The models that take over run with `HK_ESCALATED` set, so they never escalate again on their own. Escalation and `consult` run Claude Code tiers, so they need the `claude` command signed in. See [Models](05-models.md).

## Asking your agent for a new kit

With the starter skills installed, an agent knows how to build a kit for you. Ask it in the chat:

> Build me a HarnessKit kit for reviewing pull requests.

It interviews you, writes the kit into `.harness/kits/`, and proves it with `harnesskit kit check --strict --traced` before saying it's done. It looks HarnessKit's details up with `harnesskit guide`, which works offline. To give the agent the builder's own checks as well, or to use a kit you built, see [Have a kit built for you](11-build-a-kit.md#inside-an-agent) and [Use your kit](13-use-your-kit.md#in-your-agent-every-session).

## Keeping agents in sync

After you edit `harnesskit.toml` or the skills, run:

```bash
npx harnesskit sync          # rewrite the agents' files and recompile the skills; prints "Nothing to update." when current
```

Compiled skills are marked with a `.harnesskit-generated` file. `sync` rewrites only what changed, removes skills you deleted, and never touches a skills folder without the mark, so skills you wrote straight into `.claude/skills/` are safe.

## Disconnecting

```bash
npx harnesskit uninstall --agent cursor      # one agent
npx harnesskit uninstall                     # all of them
```

The config, your skills, hooks and memory stay.

## Several agents at once

Every connected agent in the project shares one memory store and one board:
- a note Codex proposes can be confirmed by Claude Code;
- a file Claude Code is editing shows up as held when Cursor tries to edit it.

The board identifies each agent by the process that started HarnessKit, such as `claude` or `codex`. Set `HK_AGENT_OWNER` to choose the name yourself, for example `HK_AGENT_OWNER=alice-claude`. See [Memory and the board](08-memory-and-board.md).

## Different project roots

`harnesskit mcp` finds the project from the folder the agent opens. It uses the nearest folder with a `harnesskit.toml`, else the git root. Claude Code's server is started with `--root ${CLAUDE_PROJECT_DIR:-.}` and Cursor's with `${workspaceFolder}`, so they work from any subfolder. In a monorepo, put a `harnesskit.toml` in each package that should have its own setup, or one at the top for a single shared setup.
