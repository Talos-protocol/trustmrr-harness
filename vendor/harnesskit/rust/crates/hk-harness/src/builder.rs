//! The `build` kit: a harness that builds harnesses.
//!
//! A person says what kind of work they need agents to do. The kit interviews them, writes a kit
//! (a spec with its scripts, samples and a README) into the project, proves it with
//! `kit check`, and hands it over. It works the way a forward-deployed engineer does:
//!
//! - **It asks instead of assuming.** `ask_user` puts one question to the person and records the
//!   answer in the interview (`.harness/build/interview.json`). At a terminal it prompts; in an
//!   agent's session the agent asks in its chat and passes the reply back; with nobody there the
//!   question is left open and the run ends `needs_answers`, to be picked up later.
//! - **It knows the product from the guide, not from memory.** The spec reference is in its
//!   brief, and the `guide` tool reads the rest.
//! - **Its result is checked like any other.** The design must be confirmed by the person, every
//!   decision must name its source, and the kit must pass `kit check --strict --traced`: every
//!   check shown to pass a right result and fail a wrong one, and a scripted task run through it.

use crate::guide::{self, GuideTools};
use crate::kit::{self, is_non_answer, Interview, Question, INTERVIEW_FILE};
use crate::presets::PresetOptions;
use crate::sandbox::Sandbox;
use crate::testing::detect_command;
use crate::workspace::{Workspace, WorkspaceOptions};
use hk_kernel::harness::{Budgets, ContextProvider, FinishSpec, Harness};
use hk_kernel::tool::{ToolDef, ToolOutput, ToolSet};
use hk_kernel::verify::{FnCheck, Verdict};
use hk_kernel::{ModelProfile, Support};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// The need as the person stated it, set by `harnesskit build` for the run it starts.
pub const NEED_ENV: &str = "HK_BUILD_NEED";

/// Said before the need wherever the need is the whole prompt (a ladder tier's session).
pub const BRIEF: &str = "Your job in this session is to BUILD A HARNESSKIT KIT for the kind of work described below. Do not do that work yourself: a description such as \"answer refund requests\" is the job the kit will give to agents later, not a request to you. Follow the builder kit's instructions: read the project, ask the person with ask_user about everything the need and the files do not settle (including a real example of one task), show them the design, write the kit under .harness/kits/, prove it with kit_check, and finish with deliver.\n\nThe need, in the person's words:";

const BUILD: &str = "You are a forward-deployed engineer for HarnessKit. A person needs a kit (a harness): a setup that lets agents do one kind of work again and again, with the right tools, a result in a fixed shape, checks that tell a right result from a wrong one, and a place for accepted results to go. You find out exactly what they need, build the kit in their project, prove that it works, and hand it over so they can run it without you.

Three rules come before everything else.

1. Never assume. Everything the kit depends on comes from one of three places: the words of the need, a file in the project, or an answer the person gave. When none of them settles something, ask with ask_user. Do not fill a gap with what is usual, likely or convenient. A wrong guess here becomes a check that blocks good work or lets bad work through, every day, for everyone who uses the kit.
2. Read before you ask. Do not ask what the project's files already say (the language, the test command, where the data is, how a script is called). Look first, then ask only what is left.
3. HarnessKit works the way its guide says, not the way you remember. The reference for specs and samples is in your first message. For anything else (the ladder, hooks, agents, settings, commands), read the page with the guide tool before you rely on it or tell the person about it.

How to ask
- One question per ask_user call, about one thing. Put the most important questions first.
- Ask about their work, in their words. They know their job, not HarnessKit: never ask \"should this check be hard or soft?\"; ask \"if a reply promises a refund larger than the order, should it be blocked, or sent with a warning?\".
- Give options when the choices are known, and say in `why` what in the kit depends on the answer.
- Ask for real examples: a real task, a result they would accept, a result they would reject and why. Examples settle more than descriptions.
- When they do not know, do not pick for them silently: propose one concrete default with your reason, and ask them to confirm it (a new question).
- When an answer is vague or contradicts another one, ask again. Do not average them.
- Do not ask what you can decide without affecting them (file names inside the kit folder, how a script is laid out).

What you must know before you build. Each point is settled by the need, a file or an answer:
1. The job. What one task looks like and who or what sends it. Get at least one real task.
2. The world. What the agent works on: files in a folder, a set of documents, tables of data, or an outside system reached through tools. Whether it may change anything.
3. The tools. Each action the agent needs that is not plain file reading or editing: what it does, how it is reached (a command, a script, an API), what it needs (credentials come from the environment, never from the spec), and whether it changes anything.
4. The result. Each field a finished task must produce, its type, and which fields are required.
5. Right and wrong. For each way a result can be wrong: can a program tell, objectively? That is a hard check, and it blocks. Is it a matter of judgment (tone, style)? That is a soft check: it gives feedback once and never blocks. Is there a check whose pass settles that the result is right? Mark it proof.
6. Landing. Where an accepted result goes (a file, a message, a ticket, an API call), and whether that can be undone or repeated. If it sends, pays, posts or deletes, it is irreversible.
7. Limits. What must never happen, what is secret, how long a task may take.
8. Use. Who runs it and how: from the terminal, inside an agent such as Claude Code, in CI, from Python or TypeScript; with which models.
9. Samples. For every check, one real result it must pass and one it must fail.

How the work goes
1. Read the brief: the project, the reference, and the interview so far (answers already given are settled: do not ask them again).
2. Look at the files the need points to.
3. Interview, until every point above is settled.
4. Play the design back. Ask one question whose id starts with `design` that describes, in plain words, what you will build: what a task is, the tools, the result's fields, each check and whether it blocks, where results go, and anything that will be a stand-in for now. Options: \"Yes, build it\" and \"No, I want changes\". If they want changes, make them, and ask again with a new id (`design-2`). Build only after a yes.
5. Write the kit into its own folder, `.harness/kits/<name>/` unless they said otherwise:
   - kit.json: the spec.
   - the scripts for its tools, checks and landing, in the language the project already uses, standard library only unless they said otherwise. Refer to them as \"$HK_SPEC_DIR/<file>\".
   - tests.json: the samples (see the reference). Every check gets a result it passes and one it fails; every tool gets a call; at least one scripted run goes through the whole kit and ends verified, and one shows a wrong result being refused.
   - requirements.json: {\"need\": \"…\", \"decisions\": [{\"decision\": \"…\", \"where\": \"checks.policy\", \"source\": \"answer:<question id>\" | \"file:<path>\" | \"need\", \"quote\": \"<the need's words, for need>\"}]}. One entry for every choice the kit makes that matters to its user: each tool, each field, each check and whether it blocks, landing, limits.
   - Do not write interview.json: the recorded interview is copied in for you when the kit is accepted, word for word.
   - README.md: what the kit is for, how to run it in each way they said they will use it (with the exact commands), what each check enforces, what is a stand-in, and how to change and re-check it.
6. Call kit_check. Fix what it reports and call it again until it passes.
7. Call deliver.

Rules for what you build
- A script that acts on the world (the landing step, a tool that sends or changes something) does nothing real when the environment variable HK_DRY_RUN is 1. kit_check sets it.
- A check prints its reason on stdout when it fails: that text is all the model gets to fix its result. It exits 0 to pass, 1 to fail, and 2 when it could not run.
- When a tool needs a system you cannot reach from here, do not invent it and do not hide it. Ask how it is reached; build against a small sample file they agree to; say in the README exactly what is a stand-in and what to change to make it real.
- Write only inside the kit's folder. Do not change the project's code or harnesskit.toml: tell the person what to change, in the README and your summary.
- Keep it small: the fewest tools, fields and checks that do the job they described. Do not add checks nobody asked for.

If ask_user says nobody is there to answer, do not guess and do not build: write no kit files until the design has a yes. Ask the rest of your questions so they are all recorded, then call deliver with status \"needs_answers\".";

pub fn ledger_path(root: &Path) -> PathBuf {
    root.join(".harness").join("build").join(INTERVIEW_FILE)
}

// ---------------------------------------------------------------------------------------------
// Asking the person

/// Who can answer a question in this run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskMode {
    /// A person at the terminal.
    Terminal,
    /// Questions come on stdin, one answer per line (tests, pipes).
    Stdin,
    /// An agent with its own chat asks the person and passes the reply back.
    Host,
    /// Nobody: questions are recorded as open.
    Nobody,
}

impl AskMode {
    pub fn resolve(host_mode: bool) -> AskMode {
        match std::env::var("HK_ASK").as_deref() {
            Ok("terminal") => return AskMode::Terminal,
            Ok("stdin") => return AskMode::Stdin,
            Ok("host") => return AskMode::Host,
            Ok("nobody") => return AskMode::Nobody,
            _ => {}
        }
        // A model ladder's tier is an agent session with nobody in its chat.
        let ladder_tier = std::env::var_os("HK_COST_FILE").is_some();
        if host_mode && !ladder_tier {
            AskMode::Host
        } else if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() {
            AskMode::Terminal
        } else {
            AskMode::Nobody
        }
    }
}

/// The terminal, opened directly: it works when stdin and stdout are pipes (an agent session's
/// MCP server, a model ladder's tier).
fn open_terminal() -> Option<(Box<dyn BufRead>, Box<dyn Write>)> {
    #[cfg(unix)]
    let (input, output) = ("/dev/tty", "/dev/tty");
    #[cfg(not(unix))]
    let (input, output) = ("CONIN$", "CONOUT$");
    let r = fs::OpenOptions::new().read(true).open(input).ok()?;
    let w = fs::OpenOptions::new().write(true).open(output).ok()?;
    Some((Box::new(BufReader::new(r)), Box::new(w)))
}

const MAX_QUESTIONS: usize = 40;

struct Asker {
    mode: AskMode,
    ledger: PathBuf,
}

fn slug(id: &str) -> String {
    let s: String = id
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    s.split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

impl Asker {
    fn load(&self) -> Interview {
        Interview::load(&self.ledger).unwrap_or_default()
    }

    fn record(&self, q: Question) -> Result<(), String> {
        let mut i = self.load();
        match i.questions.iter_mut().find(|x| x.id == q.id) {
            Some(old) => *old = q,
            None => i.questions.push(q),
        }
        i.save(&self.ledger)
    }

    /// Put the question to a person on `input`/`output`. None: nobody answered (end of input).
    fn prompt(
        q: &Question,
        default: Option<&str>,
        number: usize,
        input: &mut dyn BufRead,
        output: &mut dyn Write,
    ) -> Option<String> {
        let _ = writeln!(output, "\n── Question {number} {}", "─".repeat(48));
        let _ = writeln!(output, "{}", q.question.trim());
        if !q.why.trim().is_empty() {
            let _ = writeln!(output, "  Why I ask: {}", q.why.trim());
        }
        if !q.options.is_empty() {
            let _ = writeln!(output);
            for (n, o) in q.options.iter().enumerate() {
                let _ = writeln!(output, "  {}) {o}", n + 1);
            }
        }
        let mut hints = Vec::new();
        if !q.options.is_empty() {
            hints.push("a number, or your own answer".to_string());
        }
        hints.push("? if you don't know".to_string());
        if let Some(d) = default {
            hints.push(format!("Enter for: {d}"));
        }
        let _ = writeln!(output, "  ({})", hints.join("  ·  "));
        for _ in 0..3 {
            let _ = write!(output, "> ");
            let _ = output.flush();
            let mut line = String::new();
            match input.read_line(&mut line) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {}
            }
            let t = line.trim();
            if t.is_empty() {
                match default {
                    Some(d) => return Some(d.to_string()),
                    None => {
                        let _ = writeln!(output, "  (an answer is needed; ? if you don't know)");
                        continue;
                    }
                }
            }
            if let Ok(n) = t.parse::<usize>() {
                if n >= 1 && n <= q.options.len() {
                    return Some(q.options[n - 1].clone());
                }
            }
            return Some(t.to_string());
        }
        None
    }

    fn ask(&mut self, input: &Value) -> ToolOutput {
        let text = |k: &str| {
            input[k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        let Some(id) = text("id").map(|i| slug(&i)).filter(|i| !i.is_empty()) else {
            return ToolOutput::err(
                "ask_user needs an `id`: a short name for the question, such as refund-window.",
            );
        };
        let Some(question) = text("question") else {
            return ToolOutput::err("ask_user needs the `question`.");
        };
        let interview = self.load();
        if let Some(a) = interview.answered(&id) {
            return ToolOutput::ok(format!("`{id}` was already answered: {a}\n(To ask something else, or to ask again, use a new id.)"));
        }
        if interview.questions.len() >= MAX_QUESTIONS
            && !interview.questions.iter().any(|q| q.id == id)
        {
            return ToolOutput::err(format!("{MAX_QUESTIONS} questions have been asked. Build from what is settled, or deliver with status \"needs_answers\"."));
        }
        let options: Vec<String> = input["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect();
        let default = text("default");
        let mut q = Question {
            id: id.clone(),
            question,
            why: text("why").unwrap_or_default(),
            options,
            answer: None,
            by: String::new(),
        };
        let number = interview
            .questions
            .iter()
            .position(|x| x.id == id)
            .unwrap_or(interview.questions.len())
            + 1;

        let answer: Option<String> = match self.mode {
            AskMode::Host => match text("answer") {
                Some(a) => {
                    q.by = "agent".into();
                    Some(a)
                }
                None => {
                    if let Err(e) = self.record(q.clone()) {
                        return ToolOutput::err(e);
                    }
                    let opts = if q.options.is_empty() {
                        String::new()
                    } else {
                        format!("\nOptions to offer: {}", q.options.join(" | "))
                    };
                    return ToolOutput::ok(format!("Ask the person this now, in your chat, in these words:\n\n{}{}{opts}\n\nDo not answer it yourself, and do not go on building until they reply. Then call ask_user again with the same id (`{id}`) and their reply, word for word, as `answer`.", q.question, if q.why.is_empty() { String::new() } else { format!("\n(Why: {})", q.why) }));
                }
            },
            AskMode::Terminal => {
                q.by = "terminal".into();
                match open_terminal() {
                    Some((mut r, mut w)) => {
                        Self::prompt(&q, default.as_deref(), number, r.as_mut(), w.as_mut())
                    }
                    None if std::io::stdin().is_terminal() => Self::prompt(
                        &q,
                        default.as_deref(),
                        number,
                        &mut std::io::stdin().lock(),
                        &mut std::io::stderr(),
                    ),
                    None => None,
                }
            }
            AskMode::Stdin => {
                q.by = "terminal".into();
                Self::prompt(
                    &q,
                    default.as_deref(),
                    number,
                    &mut std::io::stdin().lock(),
                    &mut std::io::stderr(),
                )
            }
            AskMode::Nobody => None,
        };

        match answer {
            Some(a) => {
                q.answer = Some(a.clone());
                if let Err(e) = self.record(q) {
                    return ToolOutput::err(e);
                }
                if is_non_answer(&a) {
                    ToolOutput::ok(format!("The person does not know (`{id}`: \"{a}\"). Do not choose for them silently. Propose one concrete default, say why, and ask them to confirm it with a new question; or leave that part out of the kit and say so."))
                } else {
                    ToolOutput::ok(format!("Answer (recorded as `{id}`): {a}"))
                }
            }
            None => {
                // Whoever was there is gone: the rest of this run's questions stay open too.
                self.mode = AskMode::Nobody;
                q.by = String::new();
                if let Err(e) = self.record(q) {
                    return ToolOutput::err(e);
                }
                ToolOutput::err(format!("Nobody is here to answer, so `{id}` is recorded as an open question. Do not guess its answer and do not build on a guess. Ask every other question you still have, so the person can answer them all at once, then call deliver with status \"needs_answers\"."))
            }
        }
    }
}

struct BuildTools {
    asker: Asker,
    root: PathBuf,
    sandbox: Sandbox,
}

impl ToolSet for BuildTools {
    fn defs(&self) -> Vec<ToolDef> {
        let mut props = json!({
            "id": { "type": "string", "description": "A short name for the question, letters and dashes (refund-window). Decisions cite it as answer:<id>. Ids starting with `design` are the playback of the design." },
            "question": { "type": "string", "description": "One question, in the person's own terms, complete without the rest of the conversation." },
            "why": { "type": "string", "description": "What in the kit depends on the answer, in one line." },
            "options": { "type": "array", "items": { "type": "string" }, "description": "The choices, when they are known. The person can always answer in their own words." },
            "default": { "type": "string", "description": "Only at a terminal: the answer taken when the person presses Enter. Give one only when you would recommend it." }
        });
        if self.asker.mode == AskMode::Host {
            props["answer"] = json!({ "type": "string", "description": "The person's reply, word for word. Leave it out the first time: you get the words to ask in. Never fill it in yourself." });
        }
        vec![
            ToolDef::new(
                "ask_user",
                "Ask the person who needs the kit one question, and get their answer. Use it for everything the need, the project's files and earlier answers do not settle. The answer is recorded in the interview.",
                json!({ "type": "object", "properties": props, "required": ["id", "question"], "additionalProperties": false }),
            )
            .keep(),
            ToolDef::new(
                "kit_check",
                "Prove the kit you wrote: the spec loads, every script exists, every check passes its right sample and fails its wrong one, every tool answers, the scripted runs end as expected, and every decision in requirements.json names its source. Nothing real is done: scripts see HK_DRY_RUN=1. Returns what to fix.",
                json!({ "type": "object", "properties": { "spec": { "type": "string", "description": "The kit's spec, relative to the project (.harness/kits/<name>/kit.json)." } }, "required": ["spec"], "additionalProperties": false }),
            ),
        ]
    }

    fn call(&mut self, name: &str, input: &Value) -> ToolOutput {
        match name {
            "ask_user" => self.asker.ask(input),
            "kit_check" => {
                let Some(spec) = input["spec"].as_str() else {
                    return ToolOutput::err("kit_check needs the `spec` path.");
                };
                match proof(&self.root, &self.sandbox, spec, &self.asker.ledger) {
                    Ok(report) => ToolOutput::ok(report),
                    Err(report) => ToolOutput::err(report),
                }
            }
            _ => ToolOutput::err(format!("Unknown tool: {name}")),
        }
    }
}

/// Run `kit check --strict --traced` on a spec in the project, isolated like the model's own
/// commands: the scripts it runs were written in this run. Ok: the report of a kit that works.
fn proof(root: &Path, sandbox: &Sandbox, spec: &str, ledger: &Path) -> Result<String, String> {
    let rel = spec.trim().trim_start_matches("./");
    if rel.is_empty() || Path::new(rel).is_absolute() || rel.split('/').any(|p| p == "..") {
        return Err(format!(
            "The kit's spec is a path inside the project, not \"{spec}\"."
        ));
    }
    if !root.join(rel).is_file() {
        return Err(format!("There is no file {rel} in the project."));
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot find harnesskit: {e}"))?;
    let q = |p: &Path| format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"));
    let command = format!(
        "{} --project {} kit check {} --strict --traced --interview {}",
        q(&exe),
        q(root),
        q(&root.join(rel)),
        q(ledger)
    );
    let res = sandbox.run(&command, "", 900, &[]);
    let report = res.combined();
    if res.timed_out {
        Err(format!(
            "kit check did not finish within 15 minutes.\n{report}"
        ))
    } else if res.ok() {
        Ok(report)
    } else if report.trim().is_empty() {
        Err("kit check failed without saying why.".into())
    } else {
        Err(report)
    }
}

// ---------------------------------------------------------------------------------------------
// The brief

struct Brief<F: FnMut(&str) -> Option<String>> {
    name: &'static str,
    f: F,
}

impl<F: FnMut(&str) -> Option<String>> ContextProvider for Brief<F> {
    fn name(&self) -> &str {
        self.name
    }
    fn pack(&mut self, task: &str, _budget: usize) -> Option<String> {
        (self.f)(task)
    }
    // The reference and the interview are needed whole.
    fn budgeted(&self) -> bool {
        false
    }
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths)
            .any(|d| d.join(program).is_file() || d.join(format!("{program}.exe")).is_file())
    })
}

/// What the project's files say, so the builder does not ask it.
fn survey(ws: &Workspace) -> String {
    let files = ws.files();
    let mut by_ext: BTreeMap<&str, usize> = BTreeMap::new();
    for f in &files {
        let lang = match Path::new(f)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
        {
            "py" => "Python",
            "ts" | "tsx" | "mts" => "TypeScript",
            "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
            "rs" => "Rust",
            "go" => "Go",
            "java" | "kt" => "Java/Kotlin",
            "rb" => "Ruby",
            "php" => "PHP",
            "cs" => "C#",
            "sh" => "shell",
            "sql" => "SQL",
            "md" | "mdx" => "Markdown",
            "csv" => "CSV data",
            "ipynb" => "notebooks",
            _ => continue,
        };
        *by_ext.entry(lang).or_default() += 1;
    }
    let mut langs: Vec<(&str, usize)> = by_ext.into_iter().collect();
    langs.sort_by_key(|l| std::cmp::Reverse(l.1));
    let mut out = format!("{} files.", files.len());
    if langs.is_empty() {
        out.push_str(" No source files: the folder is empty or holds other kinds of files.");
    } else {
        out.push_str(&format!(
            " By kind: {}.",
            langs
                .iter()
                .take(6)
                .map(|(l, n)| format!("{l} {n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let have: Vec<&str> = ["python3", "node", "bash", "ruby", "go", "jq", "curl"]
        .into_iter()
        .filter(|p| on_path(p))
        .collect();
    out.push_str(&format!(
        "\nOn this machine's PATH: {}.",
        if have.is_empty() {
            "none of python3, node, bash".to_string()
        } else {
            have.join(", ")
        }
    ));
    let manifests: Vec<&str> = [
        "package.json",
        "pyproject.toml",
        "requirements.txt",
        "Cargo.toml",
        "go.mod",
        "Makefile",
        "Dockerfile",
        ".github/workflows",
        "README.md",
    ]
    .into_iter()
    .filter(|m| ws.root().join(m).exists())
    .collect();
    if !manifests.is_empty() {
        out.push_str(&format!("\nPresent: {}.", manifests.join(", ")));
    }
    if let Some(t) = detect_command(ws) {
        out.push_str(&format!("\nThe tests run with `{t}`."));
    }
    let root = ws.root();
    match fs::read_to_string(root.join("harnesskit.toml")) {
        Ok(toml) => {
            let lines: Vec<&str> = toml
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .take(40)
                .collect();
            out.push_str(&format!(
                "\n\nharnesskit.toml (what is set):\n{}",
                lines.join("\n")
            ));
        }
        Err(_) => out.push_str("\n\nThere is no harnesskit.toml: HarnessKit is not set up in this project yet (`harnesskit init`). The kit still works with `harnesskit run --harness <spec>`."),
    }
    let kits = root.join(".harness").join("kits");
    let existing: Vec<String> = fs::read_dir(&kits)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("kit.json").is_file())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    if !existing.is_empty() {
        out.push_str(&format!("\n\nKits already in .harness/kits/: {}. Read one before writing another: the person may want the same conventions, or a change to an existing kit instead of a new one (ask).", existing.join(", ")));
    }
    out
}

fn reference() -> String {
    let page = |slug: &str| guide::lookup(slug).unwrap_or_default();
    format!(
        "The reference for what you write. It is the guide's own text; the guide tool has the other pages ({}).\n\n{}\n\n---\n\n{}",
        guide::PAGES
            .iter()
            .map(|p| p.slug)
            .collect::<Vec<_>>()
            .join(", "),
        page("custom-kits"),
        page("test-a-kit")
    )
}

fn interview_so_far(ledger: &Path, task: &str, mode: AskMode) -> Option<String> {
    let mut i = Interview::load(ledger).unwrap_or_default();
    let same = |a: &str, b: &str| {
        a.split_whitespace().collect::<Vec<_>>() == b.split_whitespace().collect::<Vec<_>>()
    };
    // The need is the person's own words. `harnesskit build` passes them here itself, because a
    // model starting the run may reword the task; only the command can say the need changed.
    let stated = std::env::var(NEED_ENV)
        .ok()
        .filter(|n| !n.trim().is_empty());
    let need = stated.as_deref().unwrap_or(task);
    if stated.is_some() && !i.need.is_empty() && !same(&i.need, need) {
        // Another need: its answers do not carry over. Keep them for the person to look at.
        let _ = i.save(&ledger.with_file_name("previous-interview.json"));
        i = Interview::default();
    }
    if i.need.is_empty() {
        i.need = need.trim().to_string();
        let _ = i.save(ledger);
    }
    let who = match mode {
        AskMode::Terminal | AskMode::Stdin => "The person is at the terminal: ask_user puts your question to them and returns their answer.",
        AskMode::Host => "You are in the person's chat. ask_user gives you the words to ask in; ask them, wait for the reply, and call ask_user again with the reply as `answer`.",
        AskMode::Nobody => "Nobody is at a terminal in this run: ask_user records your questions as open. Record them all, then deliver with status \"needs_answers\".",
    };
    let mut out = format!(
        "{who}\n\nThe need on record, in the person's words (quote these words, not a rewording, when a decision's source is the need):\n{}\n",
        i.need.trim()
    );
    if i.questions.is_empty() {
        out.push_str("\nNothing has been asked yet.");
        return Some(out);
    }
    out.push_str("\nSettled (do not ask again):\n");
    for q in i.questions.iter().filter(|q| q.answer.is_some()) {
        out.push_str(&format!(
            "- `{}` {} → {}\n",
            q.id,
            q.question.trim(),
            q.answer.as_deref().unwrap_or("")
        ));
    }
    let open = i.open();
    if !open.is_empty() {
        out.push_str("\nAsked and still open (ask again with the same id):\n");
        for q in open {
            out.push_str(&format!("- `{}` {}\n", q.id, q.question.trim()));
        }
    }
    Some(out.trim_end().to_string())
}

// ---------------------------------------------------------------------------------------------
// The harness

fn agrees(answer: &str) -> bool {
    let a = answer.trim().to_lowercase();
    [
        "yes",
        "y",
        "ok",
        "okay",
        "go",
        "build",
        "looks good",
        "lgtm",
        "correct",
        "approved",
        "sure",
        "do it",
        "ship it",
        "confirmed",
    ]
    .iter()
    .any(|w| {
        a == *w
            || a.starts_with(&format!("{w} "))
            || a.starts_with(&format!("{w},"))
            || a.starts_with(&format!("{w}."))
            || a.starts_with(&format!("{w}!"))
    })
}

pub fn build_harness(
    root: &Path,
    profile: &ModelProfile,
    o: &PresetOptions,
) -> Result<Harness, String> {
    let ws = Workspace::open(
        root,
        WorkspaceOptions {
            sandbox: o.sandbox,
            view_lines: profile.view_lines as usize,
            ..Default::default()
        },
    )?;
    let root = ws.root();
    let ledger = ledger_path(&root);
    let mode = AskMode::resolve(o.host_mode);
    let sandbox = ws.sandbox();
    let mut h = Harness::new("build", BUILD).env(ws.clone());
    h.version = "0.1.0".into();
    h.budgets = Budgets {
        max_steps: o.max_steps.unwrap_or(120),
        max_attempts: 5,
        ..Default::default()
    };
    h.finish = Some(FinishSpec::new(
        "deliver",
        "Hand the kit over, once kit_check passes. Or, when nobody could answer your questions, stop with status \"needs_answers\".",
        json!({ "type": "object", "properties": {
            "status": { "type": "string", "enum": ["built", "needs_answers"] },
            "kit": { "type": "string", "description": "The spec you wrote, relative to the project (.harness/kits/<name>/kit.json). Required when built." },
            "summary": { "type": "string", "minLength": 20, "description": "For the person: what the kit does, how to run it, what is a stand-in, and what they still have to do. Or, for needs_answers, what you are waiting for." } },
          "required": ["status", "summary"], "additionalProperties": false }),
    ));

    let w = ws.clone();
    h.providers.push(Box::new(Brief {
        name: "The project",
        f: move |_: &str| Some(survey(&w)),
    }));
    h.providers.push(Box::new(Brief {
        name: "Reference: specs and samples",
        f: |_: &str| Some(reference()),
    }));
    let l = ledger.clone();
    h.providers.push(Box::new(Brief {
        name: "The interview so far",
        f: move |task: &str| interview_so_far(&l, task, mode),
    }));

    h.toolsets.push(Box::new(BuildTools {
        asker: Asker {
            mode,
            ledger: ledger.clone(),
        },
        root: root.clone(),
        sandbox: sandbox.clone(),
    }));
    h.toolsets.push(Box::new(GuideTools));

    let l = ledger.clone();
    h = h.check(FnCheck::new("interview.settled", move |sub: &Value| {
        let i = Interview::load(&l).unwrap_or_default();
        let open = i.open();
        if sub["status"] == "needs_answers" {
            return if open.is_empty() {
                Verdict::hard("nothing_open", "You stopped for answers, but no question is open. Ask what you need with ask_user, or build the kit.")
            } else {
                Verdict::Pass {
                    note: format!("{} open questions", open.len()),
                }
            };
        }
        if !open.is_empty() {
            return Verdict::hard(
                "open_questions",
                format!(
                    "These questions were asked and never answered: {}. Ask them again (same id), or deliver with status \"needs_answers\".",
                    open.iter().map(|q| format!("`{}`", q.id)).collect::<Vec<_>>().join(", ")
                ),
            );
        }
        match i.questions.iter().rev().find(|q| q.id.starts_with("design")) {
            None => Verdict::hard("design_not_confirmed", "The person never saw the design. Before building, describe what you will build in one ask_user question whose id starts with `design` (what a task is, the tools, the result, each check and whether it blocks, where results go), with the options \"Yes, build it\" and \"No, I want changes\"."),
            Some(q) if !agrees(q.answer.as_deref().unwrap_or("")) => Verdict::hard("design_not_confirmed", format!("The person's last word on the design (`{}`) was: \"{}\". That is not a yes. Make the changes they asked for, then ask again with a new id starting with `design`.", q.id, q.answer.as_deref().unwrap_or(""))),
            Some(_) => Verdict::pass(),
        }
    }));

    let (r, sb, l) = (root.clone(), sandbox.clone(), ledger.clone());
    h = h.check(FnCheck::new("kit.proven", move |sub: &Value| {
        if sub["status"] == "needs_answers" {
            return Verdict::Pass {
                note: "waiting for answers".into(),
            };
        }
        let Some(spec) = sub["kit"].as_str().filter(|s| !s.trim().is_empty()) else {
            return Verdict::hard("no_kit", "A built kit names its spec in `kit` (.harness/kits/<name>/kit.json).");
        };
        match proof(&r, &sb, spec, &l) {
            Ok(_) => Verdict::pass(),
            Err(report) => Verdict::hard("kit_fails", format!("The kit does not pass kit check yet. Fix these and check again with kit_check:\n{report}")),
        }
    }));
    h.proof.push("kit.proven".into());

    let r = root.clone();
    h = h.check(FnCheck::new("kit.readme", move |sub: &Value| {
        if sub["status"] == "needs_answers" {
            return Verdict::pass();
        }
        let Some(dir) = sub["kit"]
            .as_str()
            .and_then(|s| r.join(s.trim().trim_start_matches("./")).parent().map(Path::to_path_buf))
        else {
            return Verdict::pass();
        };
        match fs::read_to_string(dir.join("README.md")) {
            Err(_) => Verdict::soft("no_readme", "The kit has no README.md. Write one beside the spec: what the kit is for, the exact commands to run it in each way the person will use it, what each check enforces, what is a stand-in, and how to change and re-check it."),
            Ok(t) if !t.contains("harnesskit run") || !t.contains("kit check") => Verdict::soft("thin_readme", "The README does not show how to run the kit (`harnesskit run --harness …`) and how to re-check it after a change (`harnesskit kit check …`). Add the exact commands."),
            Ok(_) => Verdict::pass(),
        }
    }));

    let (r, l) = (root.clone(), ledger.clone());
    h.land = Some(Box::new(move |sub: &Value, support: Support| {
        let i = Interview::load(&l).unwrap_or_default();
        if sub["status"] == "needs_answers" {
            let rel = l.strip_prefix(&r).unwrap_or(&l).display().to_string();
            return Ok(json!({
                "status": "needs_answers",
                "questions": i.open().iter().map(|q| json!({ "id": q.id, "question": q.question, "options": q.options })).collect::<Vec<_>>(),
                "interview": rel,
                "next": "Run `harnesskit build` at a terminal to answer them, or give the answers as a file with `harnesskit build --answers <file.json>` ({\"<id>\": \"<answer>\"}).",
            }));
        }
        let spec = sub["kit"]
            .as_str()
            .unwrap_or("")
            .trim()
            .trim_start_matches("./")
            .to_string();
        let spec_abs = r.join(&spec);
        if support == Support::Rejected || spec.is_empty() || !spec_abs.is_file() {
            return Ok(
                json!({ "status": "not_proven", "kit": spec, "interview": l.strip_prefix(&r).unwrap_or(&l).display().to_string() }),
            );
        }
        // The interview belongs with the kit it produced: it is why the kit is the way it is.
        if let Some(dir) = spec_abs.parent() {
            if i.save(&dir.join(INTERVIEW_FILE)).is_ok() {
                let _ = fs::remove_file(&l);
            }
        }
        Ok(json!({
            "status": "built",
            "kit": spec,
            "check": format!("harnesskit kit check {spec}"),
            "run": format!("harnesskit run --harness {spec} --agent claude-code --task \"…\""),
            "readme": Path::new(&spec).with_file_name("README.md").display().to_string(),
            "questions_answered": i.questions.iter().filter(|q| q.answer.is_some()).count(),
        }))
    }));

    Ok(h)
}

/// Merge answers given as a file (`{"<id>": "<answer>"}`) into the interview.
pub fn merge_answers(root: &Path, file: &Path) -> Result<usize, String> {
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let answers: BTreeMap<String, String> = serde_json::from_str(&text).map_err(|e| {
        format!(
            "{}: {e} (expected {{\"<question id>\": \"<answer>\"}})",
            file.display()
        )
    })?;
    let ledger = ledger_path(root);
    let mut i = Interview::load(&ledger).map_err(|_| {
        "there is no interview in progress here: start one with `harnesskit build \"<what you need>\"`".to_string()
    })?;
    let mut n = 0;
    for (id, answer) in answers {
        if answer.trim().is_empty() {
            continue;
        }
        let Some(q) = i.questions.iter_mut().find(|q| q.id == id) else {
            return Err(format!(
                "{}: there is no question `{id}`. Open questions: {}",
                file.display(),
                kit::Interview::load(&ledger)
                    .map(|i| i
                        .open()
                        .iter()
                        .map(|q| q.id.clone())
                        .collect::<Vec<_>>()
                        .join(", "))
                    .unwrap_or_default()
            ));
        };
        q.answer = Some(answer.trim().to_string());
        q.by = "file".into();
        n += 1;
    }
    i.save(&ledger)?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reworded_task_does_not_restart_the_interview() {
        // A model starting the run may restate the task. Only `harnesskit build` (through
        // HK_BUILD_NEED) can say the need changed.
        let dir = std::env::temp_dir().join(format!("hk-reworded-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let ledger = dir.join("interview.json");
        let mut i = Interview {
            need: "Answer refund requests".into(),
            ..Default::default()
        };
        i.questions.push(Question {
            id: "window".into(),
            question: "How many days?".into(),
            why: String::new(),
            options: vec![],
            answer: Some("30".into()),
            by: "terminal".into(),
        });
        i.save(&ledger).unwrap();
        let brief = interview_so_far(
            &ledger,
            "Build a kit: answer refund requests",
            AskMode::Nobody,
        )
        .unwrap();
        assert!(brief.contains("Answer refund requests"), "{brief}");
        assert!(brief.contains("`window`"), "{brief}");
        let kept = Interview::load(&ledger).unwrap();
        assert_eq!(kept.need, "Answer refund requests");
        assert_eq!(kept.answered("window"), Some("30"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_yes_is_a_yes() {
        for a in ["Yes, build it", "yes", "OK", "looks good, go ahead", "LGTM"] {
            assert!(agrees(a), "{a}");
        }
        for a in [
            "No, I want changes",
            "yesterday's version was better",
            "not yet",
            "?",
            "",
        ] {
            assert!(!agrees(a), "{a}");
        }
    }

    #[test]
    fn a_question_is_put_and_its_answer_read() {
        let q = Question {
            id: "where".into(),
            question: "Where do replies go?".into(),
            why: "the landing step".into(),
            options: vec!["Email".into(), "A draft".into()],
            ..Default::default()
        };
        let mut out = Vec::new();
        let a = Asker::prompt(&q, None, 2, &mut "2\n".as_bytes(), &mut out);
        assert_eq!(a.as_deref(), Some("A draft"));
        let shown = String::from_utf8(out).unwrap();
        assert!(
            shown.contains("Question 2") && shown.contains("2) A draft"),
            "{shown}"
        );
        // Own words, a default on Enter, an empty line asked again, and nobody there.
        let mut sink = Vec::new();
        assert_eq!(
            Asker::prompt(&q, None, 1, &mut "to Slack\n".as_bytes(), &mut sink).as_deref(),
            Some("to Slack")
        );
        assert_eq!(
            Asker::prompt(&q, Some("Email"), 1, &mut "\n".as_bytes(), &mut sink).as_deref(),
            Some("Email")
        );
        assert_eq!(
            Asker::prompt(&q, None, 1, &mut "\n\n9\n".as_bytes(), &mut sink).as_deref(),
            Some("9")
        );
        assert_eq!(
            Asker::prompt(&q, None, 1, &mut "".as_bytes(), &mut sink),
            None
        );
    }

    #[test]
    fn in_an_agents_chat_the_agent_relays_the_question_and_the_answer() {
        let dir = tempfile::tempdir().unwrap();
        let mut asker = Asker {
            mode: AskMode::Host,
            ledger: dir.path().join("interview.json"),
        };
        let q = json!({ "id": "Refund window", "question": "How many days after delivery can an order be refunded?", "options": ["14", "30"] });
        let first = asker.ask(&q);
        assert!(!first.is_error);
        assert!(
            first.text().contains("Ask the person this now") && first.text().contains("14 | 30"),
            "{}",
            first.text()
        );
        assert_eq!(
            asker.load().open().len(),
            1,
            "the question is open until the reply comes back"
        );
        let mut reply = q.clone();
        reply["answer"] = json!("30 days");
        assert!(asker
            .ask(&reply)
            .text()
            .contains("recorded as `refund-window`"));
        assert_eq!(asker.load().answered("refund-window"), Some("30 days"));
        assert_eq!(asker.load().questions[0].by, "agent");
        // Asked again, it is not put to the person twice.
        assert!(asker.ask(&q).text().contains("already answered: 30 days"));
        // "I don't know" is recorded, and settles nothing.
        let unsure = asker
            .ask(&json!({ "id": "tone", "question": "Formal or friendly?", "answer": "not sure" }));
        assert!(unsure.text().contains("does not know"), "{}", unsure.text());
    }

    #[test]
    fn ids_are_slugs() {
        assert_eq!(slug(" Refund Window? "), "refund-window");
        assert_eq!(slug("design_2"), "design-2");
    }
}
