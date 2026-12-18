//! `harnesskit.toml`: one project configuration, read by every way of starting a run (the
//! command line, host mode, the native hooks, Python and TypeScript).
//!
//! Everything HarnessKit keeps lives in the project: this file, `.harness/skills/` and
//! `.harness/hooks/` (in git), and `.harness/memory/` and `.harness/runs/` (ignored by git).
//!
//! ```toml
//! [harness]
//! default = "solve"                        # a preset or a spec file
//! model = "anthropic:claude-haiku-5-5"
//! advisor = "anthropic:claude-opus-5-5"
//!
//! [memory]
//! mode = "shared"                          # shared | run | off
//! path = ".harness/memory"                 # a team path works too
//!
//! [skills]
//! paths = [".harness/skills"]
//! top_k = 3
//!
//! [policy]
//! protect = [".env*", "migrations/**"]
//! claims = "warn"                          # warn (tell, re-read, keep both) | block | off
//!
//! [[hooks]]
//! event = "before_tool"
//! tools = ["shell"]
//! command = ".harness/hooks/no-deploys.sh"
//! ```

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "harnesskit.toml";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub harness: HarnessSection,
    pub memory: MemorySection,
    pub skills: SkillsSection,
    pub policy: PolicySection,
    pub hooks: Vec<HookDecl>,
    pub agents: AgentsSection,
    pub web: WebSection,
    pub team: TeamSection,
    pub models: ModelsSection,
}

/// The model ladder: the cheapest model works first, and a task moves up only when the
/// evidence says the result is not good enough.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct ModelsSection {
    /// Tiers, cheapest first: a model, optionally with an effort (`haiku`, `haiku@high`,
    /// `sonnet`, `opus`, `anthropic:claude-opus-5-5@max`).
    pub ladder: Vec<String>,
    /// Reviews a result that has no objective evidence before it is accepted. Empty: none.
    pub verifier: String,
    /// `keep`: a stronger model continues from the previous attempt's changes (shown to it);
    /// `reset`: it starts from the state before the first attempt.
    pub handoff: String,
    /// Start at the tier similar earlier tasks in this project needed.
    pub route: bool,
    /// In an agent's own session: `auto` hands the task up when its result is rejected,
    /// `tool` only when the agent calls `escalate`, `off` never.
    pub escalation: String,
    /// The Claude Code command used to run a tier.
    pub claude: String,
    /// The conductor learns from the project's record where to start, when to check a result
    /// and how, and when to move up (`false`: every unproven result goes to the verifier).
    pub learn: bool,
    /// What a right result is worth to you, in dollars: the conductor spends up to that to be sure.
    pub value: f64,
    /// Checks the conductor may use on a result no test proves: `agree` (a second run of the
    /// same model must give the same answer) and `review` (the verifier).
    pub judges: Vec<String>,
    /// Share of accepted results sent up anyway, to learn how far acceptance can be trusted.
    pub audit: f64,
    /// A model that fixes a cheaper one's result leaves a lesson for similar tasks.
    pub lessons: bool,
    /// What a minute of waiting is worth to you, in dollars (0: time is free). The conductor
    /// counts it as cost, so a live conversation moves up or hands off sooner than a batch job.
    pub minute: f64,
    /// The model the `consult` tool asks (default: the ladder's top tier).
    pub consult: String,
    /// Consults a run may make.
    pub consults: usize,
    /// The conductor may give a model one more try with advice before moving up.
    pub retry: bool,
    /// `harness`: tiers act only through the harness's tools (sandboxed commands, checked edits;
    /// Claude Code's own Bash, Edit, Write and web tools off). `all`: their own tools too.
    pub tier_tools: String,
}

impl Default for ModelsSection {
    fn default() -> Self {
        ModelsSection {
            ladder: vec!["haiku".into(), "sonnet".into(), "opus".into()],
            verifier: "sonnet".into(),
            handoff: "keep".into(),
            route: true,
            escalation: "auto".into(),
            claude: "claude".into(),
            learn: true,
            value: 1.0,
            judges: vec!["agree".into(), "review".into()],
            audit: 0.1,
            lessons: true,
            minute: 0.0,
            consult: String::new(),
            consults: 2,
            retry: true,
            tier_tools: "harness".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct HarnessSection {
    /// The harness `run` and host mode use when none is named: a preset or a spec file.
    pub default: Option<String>,
    pub model: Option<String>,
    pub advisor: Option<String>,
    /// Ask the advisor for a plan before the first step.
    pub plan: bool,
    /// Ask the advisor to review a result before it is accepted.
    pub review: bool,
    pub sandbox: Option<String>,
    pub max_steps: Option<usize>,
    /// Model profile overrides (`context_window`, `temperature`, …).
    pub profile: Option<toml::Table>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct MemorySection {
    /// `shared`: every agent and run in the project reads and writes one store (default).
    /// `run`: notes within a run only. `off`: no memory.
    pub mode: String,
    /// Where the shared store lives, relative to the project. A team can point every
    /// project at one folder.
    pub path: String,
    /// Lessons recalled at the start of a run.
    pub recall: usize,
    /// Notes from runs whose result was verified become active at once instead of waiting
    /// for a second run or a person.
    pub trust_verified: bool,
}

impl Default for MemorySection {
    fn default() -> Self {
        MemorySection {
            mode: "shared".into(),
            path: ".harness/memory".into(),
            recall: 6,
            trust_verified: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct SkillsSection {
    /// Skill packs: folders of `<skill>/SKILL.md`, or of `<harness>/<skill>/SKILL.md`.
    pub paths: Vec<String>,
    /// Skills placed in context per run (the rest stay readable with `skill_read`).
    pub top_k: usize,
    /// Compile skills into each connected agent's own skills folder.
    pub compile: bool,
}

impl Default for SkillsSection {
    fn default() -> Self {
        SkillsSection {
            paths: vec![".harness/skills".into()],
            top_k: 3,
            compile: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct PolicySection {
    /// Paths (globs) no agent may change.
    pub protect: Vec<String>,
    /// Refuse commands that skip hooks or checks, push, or rewrite history.
    pub no_bypass: bool,
    /// Refuse changes to HarnessKit's and the agents' configuration while an agent works.
    pub config_guard: bool,
    /// Redact secrets from what the model sees.
    pub redact_secrets: bool,
    /// What happens when an agent edits a file another agent holds: `block`, `warn` or `off`.
    pub claims: String,
    /// How long an agent holds a file it edited, in minutes (renewed on every edit).
    pub lease_minutes: u64,
}

impl Default for PolicySection {
    fn default() -> Self {
        PolicySection {
            protect: Vec::new(),
            no_bypass: true,
            config_guard: true,
            redact_secrets: true,
            claims: "warn".into(),
            lease_minutes: 20,
        }
    }
}

/// A hook declared in the config: a command that gets the event as JSON on stdin and answers
/// with JSON on stdout (or nothing, for no decision).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HookDecl {
    /// One event or several (`before_tool`, `after_tool`, `before_submit`, …).
    #[serde(deserialize_with = "one_or_many")]
    pub event: Vec<String>,
    pub command: String,
    /// Only for these tools (before_tool / after_tool).
    #[serde(default)]
    pub tools: Vec<String>,
    /// Only for these harnesses.
    #[serde(default)]
    pub harness: Vec<String>,
    #[serde(default = "default_hook_timeout")]
    pub timeout_ms: u64,
    /// `allow` (fail open, default) or `deny` (fail closed).
    #[serde(default = "default_on_error")]
    pub on_error: String,
    /// Optional name (default: the command's file name).
    #[serde(default)]
    pub id: Option<String>,
}

fn default_hook_timeout() -> u64 {
    10_000
}
fn default_on_error() -> String {
    "allow".into()
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match OneOrMany::deserialize(d)? {
        OneOrMany::One(s) => vec![s],
        OneOrMany::Many(v) => v,
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct AgentsSection {
    /// The agents `init` connected (kept in sync by `harnesskit sync`).
    pub installed: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct WebSection {
    /// `brave`, `tavily`, `exa` or `searxng`: adds `web_search` and `web_fetch` to every harness.
    pub provider: Option<String>,
    /// SearXNG's base URL (the others read their key from the environment).
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct TeamSection {
    /// Tasks run at the same time.
    pub parallel: usize,
    /// The command that must pass after each merge (default: the project's detected tests).
    pub check: Option<String>,
    /// Model for the planner (default: the advisor, else the main model).
    pub planner: Option<String>,
}

impl Default for TeamSection {
    fn default() -> Self {
        TeamSection {
            parallel: 2,
            check: None,
            planner: None,
        }
    }
}

impl Config {
    /// The config of the project at `root` (defaults when there is no file).
    pub fn load(root: &Path) -> Result<Config, String> {
        let path = root.join(CONFIG_FILE);
        match fs::read_to_string(&path) {
            Ok(text) => Config::parse(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.memory.mode.as_str(), "shared" | "run" | "off") {
            return Err(format!(
                "memory.mode is shared, run or off, not \"{}\"",
                self.memory.mode
            ));
        }
        if !matches!(self.policy.claims.as_str(), "block" | "warn" | "off") {
            return Err(format!(
                "policy.claims is block, warn or off, not \"{}\"",
                self.policy.claims
            ));
        }
        for h in &self.hooks {
            for e in &h.event {
                hk_kernel::hooks::Event::parse(e)?;
            }
            if !matches!(h.on_error.as_str(), "allow" | "deny") {
                return Err(format!(
                    "hooks.on_error is allow or deny, not \"{}\"",
                    h.on_error
                ));
            }
            if h.command.trim().is_empty() {
                return Err("a hook needs a command".into());
            }
        }
        if !matches!(self.models.handoff.as_str(), "keep" | "reset") {
            return Err(format!(
                "models.handoff is keep or reset, not \"{}\"",
                self.models.handoff
            ));
        }
        if !matches!(self.models.escalation.as_str(), "auto" | "tool" | "off") {
            return Err(format!(
                "models.escalation is auto, tool or off, not \"{}\"",
                self.models.escalation
            ));
        }
        if let Some(j) = self
            .models
            .judges
            .iter()
            .find(|j| !matches!(j.as_str(), "agree" | "review"))
        {
            return Err(format!("models.judges takes agree and review, not \"{j}\""));
        }
        if !matches!(self.models.tier_tools.as_str(), "harness" | "all") {
            return Err(format!(
                "models.tier_tools is harness or all, not \"{}\"",
                self.models.tier_tools
            ));
        }
        if !(0.0..=1.0).contains(&self.models.audit) {
            return Err("models.audit is a share between 0 and 1".into());
        }
        if self.models.value.is_nan() || self.models.value <= 0.0 {
            return Err(
                "models.value is what a right result is worth, in dollars (above 0)".into(),
            );
        }
        for t in self
            .models
            .ladder
            .iter()
            .chain(std::iter::once(&self.models.verifier).filter(|v| !v.is_empty()))
        {
            crate::ladder::Tier::parse(t)?;
        }
        if let Some(p) = &self.web.provider {
            if !matches!(p.as_str(), "brave" | "tavily" | "exa" | "searxng") {
                return Err(format!(
                    "web.provider is brave, tavily, exa or searxng, not \"{p}\""
                ));
            }
        }
        Ok(())
    }

    /// The shared memory folder, absolute.
    pub fn memory_dir(&self, root: &Path) -> PathBuf {
        resolve(root, &self.memory.path)
    }

    /// Skill pack folders that exist, absolute.
    pub fn skill_dirs(&self, root: &Path) -> Vec<PathBuf> {
        self.skills
            .paths
            .iter()
            .map(|p| resolve(root, p))
            .filter(|p| p.is_dir())
            .collect()
    }

    /// The profile overrides as JSON.
    pub fn profile_json(&self) -> Option<serde_json::Value> {
        self.harness
            .profile
            .as_ref()
            .and_then(|t| serde_json::to_value(t).ok())
    }
}

/// A path from the config: `~/` is the home folder, relative paths are the project's.
pub fn resolve(root: &Path, p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    let pb = PathBuf::from(p);
    if pb.is_absolute() {
        pb
    } else {
        root.join(pb)
    }
}

/// The project root for a path: the nearest folder with `harnesskit.toml`, else the nearest
/// git repository, else the path itself.
pub fn find_root(start: &Path) -> PathBuf {
    let start = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    for dir in start.ancestors() {
        if dir.join(CONFIG_FILE).is_file() {
            return dir.to_path_buf();
        }
    }
    for dir in start.ancestors() {
        if dir.join(".git").exists() {
            return dir.to_path_buf();
        }
    }
    start
}

/// The file `init` writes: every section with its defaults, commented.
pub fn starter(model: Option<&str>, agents: &[String]) -> String {
    let model_line = match model {
        Some(m) => format!("model = \"{m}\""),
        None => {
            "# model = \"anthropic:claude-haiku-5-5\"   # for `harnesskit run` and scripts".into()
        }
    };
    let agents_line = if agents.is_empty() {
        String::new()
    } else {
        format!(
            "\n[agents]\ninstalled = [{}]\n",
            agents
                .iter()
                .map(|a| format!("\"{a}\""))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        r#"# HarnessKit: the harness for every agent and script in this project.
# Docs: harnesskit --help. Everything it keeps stays in this folder.

[harness]
default = "solve"            # solve | locate | answer | analyze | bare | team | path/to/spec.json
{model_line}
# advisor = "anthropic:claude-opus-5-5"   # consulted when a cheaper model is stuck
sandbox = "auto"             # auto | os | none

[memory]
mode = "shared"              # every agent here shares one store; run | off
path = ".harness/memory"     # point several projects at one folder to share across them

[skills]
paths = [".harness/skills"]
top_k = 3                    # skills put in context per task; the rest stay readable

[policy]
protect = [".env", ".env.*"] # paths no agent may change
claims = "warn"              # tell an agent another is editing the same file (warn), refuse it (block), or off
no_bypass = true             # refuse --no-verify, force pushes, history rewrites
redact_secrets = true

[models]
ladder = ["haiku", "sonnet", "opus"]   # the cheapest model works first; a task moves up only when the evidence says so
verifier = "sonnet"          # reviews a result no test proves, before it is accepted ("" for none)
escalation = "auto"          # in an agent's session: hand the task up when its result is rejected (auto | tool | off)
learn = true                 # learn from this project's record where to start, how to check, when to move up
value = 1.0                  # what a right result is worth to you, in dollars: higher spends more to be sure

# [[hooks]]
# event = "before_tool"      # run_start before_model after_model before_tool after_tool before_submit after_check on_stuck run_end
# tools = ["shell"]
# command = ".harness/hooks/no-deploys.sh"   # JSON in on stdin; print {{"deny": "why"}} to refuse
{agents_line}"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_starter_file_parses_to_the_defaults_and_hooks_take_one_or_many_events() {
        let c = Config::parse(&starter(
            Some("anthropic:claude-haiku-5-5"),
            &["claude-code".into()],
        ))
        .unwrap();
        assert_eq!(c.harness.default.as_deref(), Some("solve"));
        assert_eq!(c.memory.mode, "shared");
        assert_eq!(c.agents.installed, vec!["claude-code"]);
        let c = Config::parse(
            "[[hooks]]\nevent = \"before_tool\"\ncommand = \"x\"\n[[hooks]]\nevent = [\"run_start\", \"run_end\"]\ncommand = \"y\"\non_error = \"deny\"\n",
        )
        .unwrap();
        assert_eq!(c.hooks[1].event, vec!["run_start", "run_end"]);
        assert!(Config::parse("[[hooks]]\nevent = \"before_lunch\"\ncommand = \"x\"\n").is_err());
        assert!(Config::parse("[memory]\nmode = \"cloud\"\n").is_err());
        assert!(
            Config::parse("[harnes]\n").is_err(),
            "unknown sections are errors"
        );
    }
}
