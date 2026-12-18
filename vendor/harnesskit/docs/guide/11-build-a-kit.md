# 11 · Have a kit built for you

You don't have to write a kit by hand. `harnesskit build` is a kit that builds kits. You describe the work in your own words. It reads your project, asks you what it can't work out, writes the kit, and proves the kit works before handing it over.

```bash
npx harnesskit build "Answer refund requests from customers: look the order up, decide within our policy, and send the reply"
```

It behaves like an engineer sent to set HarnessKit up for you:

- **It asks instead of assuming.** Anything the kit depends on comes from your words, a file in your project, or an answer you gave. Nothing else.
- **It shows you the design before building.** You approve it, or ask for changes.
- **It proves the result.** Every check is shown to pass a right result and fail a wrong one, and a whole task is played through the kit. See [Test a kit](12-test-a-kit.md).
- **It only writes in the kit's own folder.** Your code and `harnesskit.toml` are not touched.

## What you need

A model for the builder to think with. It uses the first of these that applies:

| You have | It runs on | Flag |
|---|---|---|
| a model named on the command line | that model's API | `--model anthropic:claude-sonnet-5-5` |
| `[harness] model` set in `harnesskit.toml` | that model's API | none |
| [Claude Code](https://claude.com/claude-code) installed and signed in | your Claude Code login, on the [model ladder](05-models.md#the-ladder-opus-level-results-from-cheaper-models) | none, or `--agent claude-code` |

Designing a kit is harder than using one, so prefer a strong model here. On the ladder the builder starts at the second model (Sonnet by default), not the cheapest. The kit it builds can then run on cheaper ones.

## What a session looks like

The questions depend on your project and your answers. This is the shape of it:

```text
$ npx harnesskit build "Answer refund requests: look the order up, decide within policy, send the reply"
HarnessKit builder (your Claude Code login). It reads this project, asks you about the work, then writes a kit
into .harness/kits/ and proves it works. Nothing else in the project is changed.

── Question 1 ────────────────────────────────────────────────
Can you paste one real refund request, as it arrives?
  Why I ask: it is the task the kit will be given, and my first sample.
  (? if you don't know)
> Order A-1001: the blender arrived broken, I want my money back.

── Question 2 ────────────────────────────────────────────────
I found orders.json in this folder. Is that where an order's total and delivery date come from?
  Why I ask: the lookup tool and the policy check both read it.

  1) Yes, orders.json
  2) No, somewhere else
  (a number, or your own answer  ·  ? if you don't know)
> 1

── Question 3 ────────────────────────────────────────────────
If a reply promises a refund larger than the order's total, should it be blocked, or sent with a warning?
  Why I ask: it decides whether the amount check can stop a reply.

  1) Blocked
  2) Sent with a warning
  (a number, or your own answer  ·  ? if you don't know)
> 1
…
── Question 9 ────────────────────────────────────────────────
Here is what I will build. A task is one refund request. The agent gets one tool, order_lookup.
Its result is a decision (refund or deny), an amount and the message. A reply is blocked when
the order does not exist, the refund is over the total, or delivery was more than 30 days ago.
A reply that does not thank or apologise gets a note, and is not blocked. An accepted reply is
appended to outbox.jsonl, once; sending by email is a stand-in for now. Build it?

  1) Yes, build it
  2) No, I want changes
  (a number, or your own answer  ·  ? if you don't know)
> 1

Built and proven: .harness/kits/refund-replies/kit.json
  Read how to use it:      .harness/kits/refund-replies/README.md
  Run it:                  harnesskit run --harness .harness/kits/refund-replies/kit.json --agent claude-code --task "…"
  After changing it:       harnesskit kit check .harness/kits/refund-replies/kit.json
```

**Answering:**
- Type a number to pick an option, or type your own answer. Options are suggestions, never the only choices.
- `?` means you don't know. The builder then proposes one default, with its reason, and asks you to confirm it. It does not pick for you silently.
- When a default is offered, pressing Enter takes it.
- You can stop at any time with Ctrl-C. Your answers are kept: `harnesskit build` continues where you stopped.

## What it asks about

It needs each of these settled before it builds. It skips what your files already answer.

| | What it finds out |
|---|---|
| **The job** | What one task looks like, and who or what sends it. It asks for a real one. |
| **The world** | What the agent works on: files, documents, tables of data, or an outside system. Whether it may change anything. |
| **The tools** | Each action the agent needs, how it is reached, what it needs, whether it changes anything. |
| **The result** | Each field a finished task produces. |
| **Right and wrong** | For each way a result can be wrong: can a program tell? Then it blocks. Is it a matter of judgment? Then it only gives feedback. |
| **Landing** | Where an accepted result goes, and whether that can be undone. |
| **Limits** | What must never happen, what is secret, how long a task may take. |
| **Use** | How you will run it: terminal, an agent, CI, code. Which models. |
| **Samples** | For every check, a result it must pass and one it must fail. |

The better your first sentence, the fewer questions. Say what a task is, what a good result looks like, and where results go.

## What you get

```text
.harness/kits/refund-replies/
  kit.json            the spec: instructions, tools, the result's shape, checks, landing
  lookup.py           one script per tool, check and landing step
  policy.py
  send.py
  tests.json          samples: results each check must pass and fail, tool calls, whole runs
  requirements.json   every decision the kit makes, and where it came from
  interview.json      the questions it asked and your answers, word for word
  README.md           how to run it, what each check enforces, what is a stand-in
```

Commit the folder. `requirements.json` and `interview.json` are the record of *why* the kit is the way it is:

```json
{
  "need": "Answer refund requests: look the order up, decide within policy, send the reply",
  "decisions": [
    { "decision": "A refund larger than the order total is blocked", "where": "checks.policy", "source": "answer:over-total" },
    { "decision": "Orders are read from orders.json", "where": "tools.order_lookup", "source": "file:orders.json" },
    { "decision": "The kit sends the reply", "where": "land", "source": "need", "quote": "send the reply" }
  ]
}
```

Then use it: [Use your kit](13-use-your-kit.md).

## How "no assumptions" is enforced

It is a check, not a hope. The builder's own result is verified like any other kit's:

| Check | Blocks when |
|---|---|
| `interview.settled` | a question was asked and never answered, or you never said yes to the design |
| `kit.proven` | the kit fails `kit check --strict --traced`: a check without a passing and a failing sample, a tool no sample calls, no whole run, a missing script, or a decision that doesn't name its source |
| `kit.readme` (advice) | the README doesn't show how to run and re-check the kit |

A decision's source is one of three things, and each is verified:
- `answer:<question id>`: that question exists in the interview and you answered it. An answer of "I don't know" doesn't count.
- `file:<path>`: the file exists in your project.
- `need`, with a `quote`: your need really contains those words.

A decision the builder can't back with one of these doesn't pass, so it has to ask you.

## When nobody can answer

In CI, in a script, or when you close the terminal, there is nobody to ask. The builder then records its questions and stops, instead of guessing:

```text
The builder needs 3 answers before it can build:
  order-source: Where does an order's total and delivery date come from?
  over-total: If a reply promises a refund larger than the order's total, should it be blocked, or sent with a warning?
      - Blocked
      - Sent with a warning
  landing: Where should an accepted reply go?
Answer at a terminal with `harnesskit build`, or with a file:
  harnesskit build --answers answers.json     ({"order-source": "<your answer>"})
```

The command exits with code `3`. Answer either way:

```bash
npx harnesskit build                          # at a terminal: it asks the open questions
```

```bash
cat > answers.json <<'EOF'
{ "order-source": "orders.json in the repo root", "over-total": "Blocked", "landing": "Append to outbox.jsonl" }
EOF
npx harnesskit build --answers answers.json   # it may come back with follow-up questions
```

The interview in progress is in `.harness/build/interview.json`. You can read it, but answer through the command so the answers are checked against the questions.

## Inside an agent

In Claude Code, Codex, Cursor and the other [connected agents](03-agents.md), just ask:

> Build me a HarnessKit kit for answering refund requests.

`harnesskit init --starter-skills` installs a `building-kits` skill that teaches the agent the same method: read the project, interview you in the chat, play the design back, write the kit, and prove it with `harnesskit kit check --strict --traced`. The agent reads the guide offline with `harnesskit guide`.

To give an agent the builder kit itself, with its checks, add a second MCP server next to the project's own. For Claude Code, in `.mcp.json`:

```json
{
  "mcpServers": {
    "harnesskit-build": { "command": "npx", "args": ["--no-install", "harnesskit", "mcp", "--root", "${CLAUDE_PROJECT_DIR:-.}", "--harness", "build"] }
  }
}
```

The agent then asks you each question in the chat and records your reply. It cannot finish until you have confirmed the design and the kit passes.

## Options

| Flag | Meaning |
|---|---|
| `"<need>"` | What you need, in your words. Left out: asked at the terminal, or the interview in progress is continued. |
| `--model M` | Build with a model API (`provider:model`). |
| `--agent claude-code` | Build on the model ladder through your Claude Code login. |
| `--answers FILE` | Answers to open questions: `{"<question id>": "<answer>"}`. |
| `--fresh` | Forget the interview in progress and start over. |
| `--max-steps N` | The builder's step limit (default 120). |
| `--sandbox auto\|os\|none` | Isolation for the commands the builder runs, including trying your kit's scripts. |
| `--json` | Print the run's full record instead of the summary. |

**Exit codes:** `0` a kit was built and proven; `3` it is waiting for your answers; `1` it stopped before a kit passed; `2` a usage error.

## Edge cases

| Situation | What happens |
|---|---|
| You give a different need while an interview is in progress | A new interview starts. The old one is kept as `.harness/build/previous-interview.json`. |
| You answer "I don't know" | It is recorded, and it settles nothing: the builder must propose a default and get your yes, or leave that part out and say so in the README. |
| You say no to the design | It makes the changes and shows you the design again. It can't deliver on a no. |
| A tool needs a system the builder can't reach (an API, a database) | It asks how the system is reached, builds against a small sample you agree to, and lists in the README what is a stand-in and what to change to make it real. |
| The kit's landing sends, pays or posts | It marks the kit `irreversible` and makes the script do nothing real when `HK_DRY_RUN=1`, so proving the kit never acts on the world. |
| A kit with that name already exists | It reads it first, and asks whether you want a new kit or a change to that one. |
| The builder runs out of steps | Your answers are kept. Run `harnesskit build` again to continue; raise the limit with `--max-steps`. |
| You want to change a built kit later | Edit it by hand and run `kit check`, or run `harnesskit build "change the refund kit so that …"`. |
| The builder's questions don't appear (ladder, unusual terminals) | The questions are recorded as open instead. Answer with `harnesskit build --answers`, or use `--model` so the builder runs in the command itself. |

## By hand instead

`harnesskit kit new <name>` writes a small working kit to start from, and [Your own kit](10-custom-kits.md) is the reference for every field. Whichever way a kit was made, [`kit check`](12-test-a-kit.md) proves it.
