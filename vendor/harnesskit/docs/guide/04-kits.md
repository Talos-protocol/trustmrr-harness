# 4 · The kits

A kit (a *harness*) is a setup for one kind of work. Each kit fixes:
- what the agent sees before it starts (the brief);
- which tools it gets;
- what its result must look like;
- how the result is checked;
- where the result goes.

You pick a kit per run. The project's default is `[harness] default` in `harnesskit.toml`, which is `solve` unless you change it.

```bash
npx harnesskit harnesses        # the list, with one line each
```

| Kit | For | Changes files? | Needs | Result |
|---|---|---|---|---|
| [`solve`](#solve-change-code-and-prove-it) | Fixing bugs, building features, refactoring | Yes | a code folder; tests help a lot | the change, plus a summary |
| [`locate`](#locate-find-the-files-a-report-is-about) | Triage: which files an issue is about | No | a code folder | up to 5 files, most likely first |
| [`answer`](#answer-questions-over-documents) | Questions answered from a set of documents | No | a documents file (JSON) | a short answer, with the chain of facts behind it |
| [`analyze`](#analyze-questions-about-csv-or-sqlite-data) | Questions about CSV or SQLite data | No | `.csv` / `.sqlite` / `.db` files | an answer and the SQL that produced it |
| [`plan`](#plan-split-a-change-into-tasks) | Splitting a large change into tasks | No | a code folder | a task graph (used by `team`) |
| [`bare`](#bare-the-plain-loop) | Anything; a baseline without the harness's help | Yes | a folder | the model's final message |
| `team` | A change too big for one run | Yes, through merges | a clean git repository | merged commits. See [Teams](06-teams.md). |
| [`build`](#build-have-a-kit-made-for-your-work) | Making a kit for your own kind of work | Only the new kit's folder | you, to answer its questions | a proven kit in `.harness/kits/` |
| your own | Support replies, reviews, data rules, document answers… | You decide | a JSON spec | You decide. See [Your own kit](10-custom-kits.md). |

Running a kit:

```bash
# In an agent (Claude Code, Codex…): set the project's default, or give the MCP server --harness
# From the terminal, on the model ladder (your Claude Code login):
npx harnesskit run --agent claude-code --harness locate --task "Checkout crashes with KeyError: 'sku'"
# From the terminal, with a model API (embedded mode):
npx harnesskit run --model anthropic:claude-haiku-5-5 --harness analyze --workspace data/ --task "Total of paid orders?"
```

What every kit has in common:
- **Checks are honest.** Hard checks block only on objective evidence: a file that doesn't exist, SQL that doesn't run, a test that used to pass and now fails. Everything else is a soft check, which gives one round of feedback and never blocks.
- **The result is labeled.** `verified` (proved), `partial`, `unverified` (nothing objective proves or disproves it) or `rejected`. A run never ends empty-handed when a result exists.
- **Budgets.** A run stops after a maximum number of model steps (below; change it with `--max-steps` or `[harness] max_steps`). After a failed submission the model gets a few more attempts.
- **Memory and skills.** The brief includes the skills that fit and what shared memory recalls (except `bare`).
- **Recorded.** Every run is journaled in `.harness/runs/<id>/` and can be replayed without a model. See [Runs](18-runs.md).

---

## `solve`: change code and prove it

For bug fixes, features and refactors in any language.

**The brief** (worked out by code, before the model's first step):
- **Code related to the task:** files and definitions ranked by relevance (`line: signature`). Small files the task points at are shown whole, so the model can start changing them right away.
- **Tests:** the detected test command and, when the suite is quick, the tests that fail *before* the change. A slow suite isn't run up front (a 3-minute limit): the baseline is taken in the background on a copy of the code, and the regression check waits for it.
- Matching skills and recalled memory.

**Tools:** `fs_list`, `fs_search`, `fs_view`, `code_locate`, `code_symbol`, `fs_edit`, `fs_write`, `shell` (sandboxed), plus memory, board and `artifact_read`.

**Finish:** `submit` with a `summary`, and optionally the `test_command` the model used.

**Checks:**

| Check | Kind | Fails when |
|---|---|---|
| `change.exists` | hard | no file changed |
| `change.parses` | hard | a changed file no longer parses |
| `tests.regression` | hard | a test that passed before the change fails after it |

A test that failed before and passes after **proves** the change, so the result is `verified`. With no test that proves it, the result is `unverified`. On the model ladder, the conductor then decides whether to check it with a second run or a review. See [Models](05-models.md).

**How the test command is found**, in this order:
1. an executable script with a `#!` line: `check`, `test`, `run_tests`, `run_tests.sh`, `scripts/test`, `scripts/check`, `bin/test`;
2. a `Makefile` with a `test:` target (when there's no `package.json` or `Cargo.toml`);
3. Python test files: `pytest` when installed, else `unittest`;
4. `package.json` with a `test` script: `npm test`;
5. `Cargo.toml`: `cargo test`;
6. `go.mod`: `go test ./...`;
7. a `Makefile` with a `test:` target.

To use your own command, add an executable `./test` or `scripts/test` script, which wins over everything else. A test command the model reports and that really runs tests is remembered for later runs.

**Budget:** 60 steps, 4 attempts.

**Tips**
- State the expected behaviour precisely: inputs, outputs, exact messages. The model is told to list every requirement in the task before starting.
- A failing test that reproduces the bug is the best thing you can give it. With one, the result can be proved.
- The model is told not to change or delete existing tests, and a test it breaks fails `tests.regression`.

---

## `locate`: find the files a report is about

Triage without touching anything. Given an issue, a stack trace or a description of a behaviour, it names the source files that must change.

**Brief:** files and definitions ranked against the report.
**Tools:** read-only: `fs_list`, `fs_search`, `fs_view`, `code_locate`, `code_symbol`. No shell, no edits.
**Finish:** `report` with `files` (1 to 5 repository-relative paths, most likely first) and an optional `reason`.

**Checks:**
- `files.exist` (hard): none of the reported paths is a file in the repository.
- `files.source` (soft): every reported file is a test.

**Result:** the model's files first, then, when it named fewer than five, the next most relevant non-test files from the code index, up to five in all.

**Budget:** 30 steps, 3 attempts.

```bash
npx harnesskit run --agent claude-code --harness locate --issue acme/shop#12
```

---

## `answer`: questions over documents

Multi-hop research: questions that chain several facts across documents ("the capital of the country where X was born").

**Needs** a documents file, JSON, a list of `{url, title, text}`:

```json
[
  { "url": "wiki/Marie_Curie", "title": "Marie Curie", "text": "Marie Curie was born in Warsaw…" },
  { "url": "wiki/Warsaw", "title": "Warsaw", "text": "Warsaw is the capital of Poland…" }
]
```

By default it is read from `.harnesskit/corpus.json` in the workspace. Note `.harnesskit`, not `.harness`. Give another file with `--corpus path/to/docs.json`. Documents are split into passages named `P1`, `P2`, …, so the model can cite and follow them.

**Tools:** `search` (returns whole passages, not snippets), `related` (unread passages that mention the same people, places or things as one already read: how a chain is followed) and `read`.
**Finish:** `answer` with `steps` (one per fact: the question it settles, the passage, its answer) and the final short `answer`.

**Checks:**
- `answer.given` (hard): not an answer ("unknown", empty and the like).
- `answer.in_passages` (soft): the answer doesn't appear in any passage.
- `steps.chain` (soft): the final answer isn't the last step's answer.

**Result:** the answer, cleaned and written in the documents' own wording. It is also written to `ANSWER.txt` in the workspace.

**Budget:** 16 steps, 3 attempts.

To search the web instead of a fixed set of documents, add a `[web]` provider (see [Configuration](16-configuration.md#web)). It adds `web_search` and `web_fetch` to every kit.

---

## `analyze`: questions about CSV or SQLite data

**Needs** `.csv`, `.sqlite`, `.sqlite3` or `.db` files directly in the workspace folder; subfolders are not read. Point `--workspace` at the folder that holds them.
- CSV files become tables.
- SQLite files are attached under their file name.
- The connection is **query-only**, enforced by the database itself, so no query can change your data.

**Brief:** every table with its columns, types and row count.
**Tools:** `data_tables`, `data_profile` (per column: nulls, distinct values, minimum, maximum, most common values) and `data_sql`. Long results are shortened and stay readable by handle.
**Finish:** `answer` with the final `sql` and the `answer` taken from its result.

**Checks:**
- `sql.runs`: hard when the final query fails; soft when it returns no rows.
- `answer.from_result` (soft): numbers in the answer that aren't in the final query's result.

**Result:** also written to `answer.json` in the workspace.

**Budget:** 30 steps, 3 attempts.

```bash
npx harnesskit run --model anthropic:claude-haiku-5-5 --harness analyze --workspace data/ \
  --task "What was the total of paid orders in March, in dollars?"
```

Add your own rules with a hard check (`totals reconcile`) or a hook (`every query filters on status`), from Python or TypeScript. See [From code](15-from-code.md).

---

## `plan`: split a change into tasks

The planner `harnesskit team` uses. It is read-only. Its result is a task graph: each task has an id, a description, the files it owns, the tasks it depends on and, optionally, a model. The graph is checked for unique ids, no cycles, and dependencies that exist. You rarely run it directly: use `harnesskit team --dry-run` to see a plan. See [Teams](06-teams.md).

---

## `bare`: the plain loop

The kernel's loop with plain file and shell tools: no code index, no brief, no checks, no memory. The model works until it stops calling tools, and its final message is the result.

Use it as a baseline, to measure what the other kits add, or for small jobs where you want none of the structure.

**Budget:** 60 steps, 1 attempt.

---

## `build`: have a kit made for your work

When none of the kits above fits, this one makes the kit that does. It reads the project, asks you about the work, shows you the design, writes the kit into `.harness/kits/<name>/`, and proves it with [`kit check`](12-test-a-kit.md).

```bash
npx harnesskit build "Review pull requests: report bugs with the file and line, and write the review to REVIEW.md"
```

**Brief:** what the project's files already settle (languages, test command, existing kits, config), the spec reference, and the interview so far.
**Tools:** the file and shell tools, plus `ask_user` (one question to you, recorded), `guide` (the user guide) and `kit_check`.
**Finish:** `deliver` with the kit's spec, or `needs_answers` when nobody could answer.

**Checks:**
- `interview.settled` (hard): a question is still open, or you never approved the design.
- `kit.proven` (hard, proof): the kit fails `kit check --strict --traced`.
- `kit.readme` (soft): the README doesn't say how to run and re-check the kit.

**Budget:** 120 steps, 5 attempts. See [Have a kit built for you](11-build-a-kit.md).

---

## Choosing well

- Code to change → `solve`. Only need to know *where*? → `locate` is cheaper and can't break anything.
- A question → `answer` if the facts are in documents, `analyze` if they're in tables.
- More than a few files, or parts that can proceed in parallel → `team`.
- None of these fit → describe the work to `harnesskit build` ([Have a kit built for you](11-build-a-kit.md)), or write a spec yourself ([Your own kit](10-custom-kits.md)). When a built-in kit is close, start from it with `"extends"` and change only what differs ([cookbook](14-kit-cookbook.md#add-your-rules-to-a-built-in-kit)).
