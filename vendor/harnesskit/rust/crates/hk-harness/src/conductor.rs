//! The conductor: the part of the model ladder that learns from the project's own record.
//!
//! Every attempt the ladder makes is kept as experience on the board (`experience`): the kind
//! of task (the harness), the model, what the engine's evidence said, which check the result went
//! through and its verdict, the result itself in a comparable form, and what it cost. Later
//! events label it right or wrong without a person:
//!
//! - tests that failed before the change pass after it: right;
//! - no result, or the checks rejected it: wrong;
//! - the next model, run after this result was sent up, gave the same result: right (the check
//!   that sent it up was wrong); it changed the result: wrong;
//! - `harnesskit models rate <ladder> right|wrong`: what a person says.
//!
//! A result a check passed is normally accepted, so nothing shows whether it was right. A small
//! share of them is **audited** (sent up anyway) and their labels count `1/p` times, so the
//! estimates stay unbiased (inverse-propensity weighting).
//!
//! From those labels, per kind of task, with earlier tasks that resemble this one counting more,
//! the conductor estimates: how often each model's unproven result is right, how often it ends
//! with no result or with tests that prove it, what each model and check costs, and for each
//! check how often it passes a right result and catches a wrong one. It then decides by expected
//! value, `value × P(right) − cost`, solved backwards over the ladder (cascade routing):
//!
//! - **where to start**: a model that is rarely right on this kind of task is skipped;
//! - **after an unproven result**: accept it, check it (a second run of the same model whose
//!   answer must agree, or a review by a stronger model), or send it up;
//! - **where to send it**: the next model worth its cost, not always the next one.
//!
//! Decisions sample the estimates from their posteriors (Thompson sampling), so checks it knows
//! little about still get tried; until a model has enough labeled results on a kind of task, its
//! results are always checked and it is never skipped, and until three ladders have run on a
//! kind of task it decides on the estimates' means.
//!
//! When a stronger model fixes what a cheaper one got wrong, it writes a one-line **lesson**; the
//! next tasks of that kind get the lessons that match them, and each lesson's record (helped or
//! not) decides whether it keeps being recalled.
//!
//! Ideas from: cascade routing (Dekoninck et al., "A Unified Approach to Routing and Cascading
//! for LLMs"); learning from which escalations change the outcome ("Signed Rescue Routing");
//! agreement between samples as a deferral signal (agreement-based cascades); routing from a
//! memory of verified outcomes (Agent-as-a-Router); strategies passed from the strong model to
//! the weak one through a similarity store (Inter-Cascade), distilled from failures as well as
//! successes (ReasoningBank) and kept as itemized entries with helped/hurt counts (ACE).

use crate::board::now_ms;
use hk_memory::{Draft, Memory, SearchOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------------------------------------
// Experience

/// One attempt, as the project remembers it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Exp {
    pub ladder: String,
    pub harness: String,
    pub task: String,
    pub step: usize,
    pub tier: usize,
    pub model: String,
    /// `strong`, `weak` or `none` (see [`crate::ladder::Evidence`]).
    pub evidence: String,
    /// The check an unproven result went through: `agree`, `review`; none when it was accepted
    /// or sent up without one.
    #[serde(default)]
    pub judge: Option<String>,
    /// The check's verdict: true when it passed the result.
    #[serde(default)]
    pub verdict: Option<bool>,
    /// What the conductor did with the result: `accept`, `check`, `escalate`, `keep`.
    #[serde(default)]
    pub action: String,
    /// Sent up although it was accepted, to learn how far acceptance can be trusted.
    #[serde(default)]
    pub audited: bool,
    /// How likely that audit was; its label counts `1/propensity` times.
    #[serde(default = "one")]
    pub propensity: f64,
    /// The result in a comparable form: `a:<answer>`, `f:<first file>`, or `t:<hash of the change>`.
    #[serde(default)]
    pub answer: Option<String>,
    /// The result can be checked by a second run (an answer, no change to tracked files).
    #[serde(default)]
    pub comparable: bool,
    /// Whether the result was right, once something showed it.
    #[serde(default)]
    pub label: Option<bool>,
    #[serde(default)]
    pub label_source: Option<String>,
    pub cost: f64,
    #[serde(default)]
    pub judge_cost: f64,
    /// Wall time of the attempt and of its check, in seconds.
    #[serde(default)]
    pub wall_s: f64,
    #[serde(default)]
    pub judge_wall_s: f64,
    /// This attempt's result is the ladder's outcome.
    #[serde(default)]
    pub outcome: bool,
    /// Lessons from memory the attempt was given (memory ids).
    #[serde(default)]
    pub lessons: Vec<String>,
    /// A second try by the same model, after its first was not accepted, with advice (the
    /// reviewer's reasons or a stronger model's).
    #[serde(default)]
    pub retry: bool,
}

fn one() -> f64 {
    1.0
}

/// Label each attempt of a finished ladder from what happened after it.
pub fn label(steps: &mut [Exp]) {
    label_with(steps, &[])
}

/// How far apart two changes to the code are: the share of changed lines (whitespace aside) that
/// one has and the other does not. 0 = the same change.
pub fn change_distance(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    a.symmetric_difference(b).count() as f64 / union as f64
}

/// Below this distance a code change is the same one; at or above the other, the next model
/// rewrote it. Between the two, an edit may be cosmetic or may be the one-line fix that made it
/// work, so nothing is learned from it.
const SAME_CHANGE: f64 = 0.0;
const REWRITTEN: f64 = 0.5;

/// [`label`], with each attempt's changed lines when the results are changes to code: a code
/// attempt is right when the next model left its change as it was, wrong when it rewrote at least
/// half of it, and unlabeled in between (any edit used to count as a correction, which taught the
/// conductor that cheap models are never right about code).
pub fn label_with(steps: &mut [Exp], changes: &[Option<BTreeSet<String>>]) {
    for i in 0..steps.len() {
        if steps[i].label.is_some() {
            continue;
        }
        let (l, why): (Option<bool>, String) = match steps[i].evidence.as_str() {
            "strong" => (
                Some(true),
                "tests that failed before pass after the change".into(),
            ),
            "none" => (Some(false), "no result, or the checks rejected it".into()),
            _ => match (i + 1..steps.len())
                .find(|&j| steps[j].tier > steps[i].tier || steps[j].evidence == "strong")
                .map(|j| &steps[j])
            {
                Some(next) if next.evidence != "none" => match (&steps[i].answer, &next.answer) {
                    (Some(a), Some(b)) if a == b => {
                        (Some(true), "the next model gave the same result".into())
                    }
                    (Some(a), Some(b)) if a.starts_with("t:") && b.starts_with("t:") => {
                        match (
                            changes.get(i).and_then(|c| c.as_ref()),
                            (i + 1..steps.len())
                                .find(|&j| {
                                    steps[j].tier > steps[i].tier || steps[j].evidence == "strong"
                                })
                                .and_then(|j| changes.get(j))
                                .and_then(|c| c.as_ref()),
                        ) {
                            (Some(x), Some(y)) => {
                                let d = change_distance(x, y);
                                if d <= SAME_CHANGE {
                                    (Some(true), "the next model kept the change".into())
                                } else if d >= REWRITTEN {
                                    (
                                        Some(false),
                                        format!(
                                            "the next model rewrote {:.0}% of the change",
                                            100.0 * d
                                        ),
                                    )
                                } else {
                                    (None, String::new())
                                }
                            }
                            _ => (None, String::new()),
                        }
                    }
                    (Some(_), Some(_)) => (Some(false), "the next model changed the result".into()),
                    _ => (None, String::new()),
                },
                _ => (None, String::new()),
            },
        };
        steps[i].label = l;
        if l.is_some() {
            steps[i].label_source = Some(why);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// What the experience says

/// What earlier attempts of one model on one kind of task show (weights: similar tasks count more,
/// audited labels count `1/propensity`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct ModelStats {
    pub attempts: f64,
    pub strong: f64,
    pub weak: f64,
    pub none: f64,
    /// Labeled unproven results.
    pub right: f64,
    pub wrong: f64,
    /// Attempts whose outcome is known (proved, failed, or labeled), not weighted.
    pub known: f64,
    /// Labeled unproven results, not weighted.
    pub labeled_n: f64,
    pub cost: f64,
    pub cost_n: f64,
    pub wall: f64,
}

/// How one check did on one model's results.
#[derive(Debug, Clone, Default, Serialize)]
pub struct JudgeStats {
    pub runs: f64,
    pub pass_right: f64,
    pub pass_wrong: f64,
    pub fail_right: f64,
    pub fail_wrong: f64,
    /// Labeled results that passed (the ones audits reach).
    pub passes_labeled: f64,
    pub cost: f64,
    pub cost_n: f64,
    pub wall: f64,
}

#[derive(Debug, Clone, Default)]
pub struct Experience {
    pub models: BTreeMap<String, ModelStats>,
    /// Keyed `judge|model`; `none|model` holds accepted-without-a-check results.
    pub judges: BTreeMap<String, JudgeStats>,
    /// (unproven results a second run could check, all unproven results)
    pub comparable: (f64, f64),
    /// Earlier ladders on this kind of task.
    pub ladders: usize,
    /// Earlier ladders on tasks like this one.
    pub similar: usize,
    /// Second tries with advice, per model: (right, wrong), weighted like the rest.
    pub retries: BTreeMap<String, (f64, f64)>,
}

pub fn words(s: &str) -> BTreeSet<String> {
    hk_core::text::tokenize(s)
        .into_iter()
        .filter(|w| w.len() > 2)
        .collect()
}

fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    let inter = a.intersection(b).count() as f64;
    let union = (a.len() + b.len()) as f64 - inter;
    if union > 0.0 {
        inter / union
    } else {
        0.0
    }
}

impl Experience {
    /// The experience of one kind of task, with earlier tasks that resemble `task` counting up to
    /// four times as much.
    pub fn from_rows(rows: &[Exp], task: &str) -> Experience {
        let mine = words(task);
        let mut e = Experience::default();
        let mut ladders = BTreeSet::new();
        let mut similar = BTreeSet::new();
        let mut sims: BTreeMap<String, f64> = BTreeMap::new();
        for r in rows {
            let sim = *sims
                .entry(r.ladder.clone())
                .or_insert_with(|| jaccard(&mine, &words(&r.task)));
            let w = if sim >= 0.3 { 1.0 + 3.0 * sim } else { 1.0 };
            ladders.insert(r.ladder.clone());
            if sim >= 0.3 {
                similar.insert(r.ladder.clone());
            }
            let m = e.models.entry(r.model.clone()).or_default();
            m.attempts += w;
            match r.evidence.as_str() {
                "strong" => m.strong += w,
                "none" => m.none += w,
                _ => m.weak += w,
            }
            m.cost += r.cost;
            m.cost_n += 1.0;
            m.wall += r.wall_s;
            if r.evidence != "weak" || r.label.is_some() {
                m.known += 1.0;
            }
            if r.retry {
                let x = e.retries.entry(r.model.clone()).or_default();
                match r.label {
                    Some(true) => x.0 += w,
                    Some(false) => x.1 += w,
                    None => {}
                }
            }
            if r.evidence == "weak" {
                e.comparable.1 += 1.0;
                if r.comparable {
                    e.comparable.0 += 1.0;
                }
                // A passed result is labeled only when audited: weight it back up.
                let lw = if r.audited && r.propensity > 0.0 {
                    w / r.propensity
                } else {
                    w
                };
                match r.label {
                    Some(true) => m.right += lw,
                    Some(false) => m.wrong += lw,
                    None => {}
                }
                if r.label.is_some() {
                    m.labeled_n += 1.0;
                }
                let judge = match (&r.judge, r.action.as_str()) {
                    (Some(j), _) => Some(j.clone()),
                    (None, "accept") => Some("none".to_string()),
                    _ => None,
                };
                if let Some(j) = judge {
                    let js = e.judges.entry(format!("{j}|{}", r.model)).or_default();
                    js.runs += w;
                    if r.judge.is_some() {
                        js.cost += r.judge_cost;
                        js.cost_n += 1.0;
                        js.wall += r.judge_wall_s;
                    }
                    let pass = r.verdict.unwrap_or(true);
                    match (pass, r.label) {
                        (true, Some(true)) => js.pass_right += lw,
                        (true, Some(false)) => js.pass_wrong += lw,
                        (false, Some(true)) => js.fail_right += lw,
                        (false, Some(false)) => js.fail_wrong += lw,
                        _ => {}
                    }
                    if pass && r.label.is_some() {
                        js.passes_labeled += 1.0;
                    }
                }
            }
        }
        e.ladders = ladders.len();
        e.similar = similar.len();
        e
    }

    fn labeled(&self, model: &str) -> f64 {
        self.models.get(model).map(|m| m.known).unwrap_or(0.0)
    }
}

// ---------------------------------------------------------------------------------------------
// Priors: what the conductor assumes about a model or a check it has not seen on a kind of task

const PRIOR: f64 = 4.0;

fn family(model: &str) -> &'static str {
    let m = model.to_lowercase();
    if m.contains("haiku") {
        "haiku"
    } else if m.contains("sonnet") {
        "sonnet"
    } else if m.contains("opus") || m.contains("fable") {
        "opus"
    } else {
        "other"
    }
}

fn prior_right(model: &str) -> f64 {
    match family(model) {
        "haiku" => 0.6,
        "sonnet" => 0.75,
        "opus" => 0.85,
        _ => 0.7,
    }
}

/// Seconds a session of this model takes, before the project's record says otherwise.
fn prior_wall(model: &str) -> f64 {
    match family(model) {
        "haiku" => 20.0,
        "sonnet" => 30.0,
        "opus" => 40.0,
        _ => 30.0,
    }
}

fn prior_cost(model: &str) -> f64 {
    match family(model) {
        "haiku" => 0.01,
        "sonnet" => 0.08,
        "opus" => 0.15,
        _ => 0.05,
    }
}

/// (passes a right result, catches a wrong one)
fn prior_judge(judge: &str) -> (f64, f64) {
    match judge {
        "agree" => (0.85, 0.5),
        "review" => (0.85, 0.6),
        _ => (1.0, 0.0),
    }
}

// ---------------------------------------------------------------------------------------------
// Random draws (seeded, so a decision can be replayed)

pub struct Rng(u64);

impl Rng {
    pub fn seeded(seed: &str) -> Rng {
        Rng(seed.bytes().fold(0x9E37_79B9_7F4A_7C15u64, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0100_0000_01B3)
        }))
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        let (u, v) = (self.unit(), self.unit());
        (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos()
    }
    /// Marsaglia and Tsang.
    fn gamma(&mut self, shape: f64) -> f64 {
        if shape < 1.0 {
            return self.gamma(shape + 1.0) * self.unit().powf(1.0 / shape);
        }
        let d = shape - 1.0 / 3.0;
        let c = 1.0 / (9.0 * d).sqrt();
        loop {
            let x = self.normal();
            let v = (1.0 + c * x).powi(3);
            if v <= 0.0 {
                continue;
            }
            let u = self.unit();
            if u.ln() < 0.5 * x * x + d - d * v + d * v.ln() {
                return d * v;
            }
        }
    }
    pub fn beta(&mut self, a: f64, b: f64) -> f64 {
        let x = self.gamma(a.max(1e-3));
        let y = self.gamma(b.max(1e-3));
        x / (x + y)
    }
}

// ---------------------------------------------------------------------------------------------
// Deciding

#[derive(Debug, Clone, Serialize)]
struct TierParams {
    p: f64,
    strong: f64,
    none: f64,
    cost: f64,
    labeled: f64,
}

#[derive(Debug, Clone, Serialize)]
struct JudgeParams {
    pass_right: f64,
    catch_wrong: f64,
    cost: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "do", content = "with", rename_all = "snake_case")]
pub enum Action {
    Accept,
    Check(String),
    Escalate(usize),
}

/// What to do with a result that failed (no result, rejected, a failed check).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "do", content = "with", rename_all = "snake_case")]
pub enum FailAction {
    /// Send it to this tier.
    Up(usize),
    /// Let the same model try once more, with advice.
    Retry,
}

#[derive(Debug, Clone, Serialize)]
pub struct Decision {
    pub action: Action,
    pub why: String,
    /// The expected value of each option, for the record.
    pub values: BTreeMap<String, f64>,
}

/// Below this many labeled results of a model on a kind of task, its unproven results are always
/// checked and the model is never skipped.
const KNOWN_TO_ACCEPT: f64 = 5.0;
const KNOWN_TO_SKIP: f64 = 3.0;

pub struct Conductor {
    /// Model labels, cheapest first.
    pub tiers: Vec<String>,
    /// Checks available: `agree` (a second run of the same model), `review` (the verifier).
    pub judges: Vec<String>,
    /// What a right result is worth, in dollars.
    pub value: f64,
    pub exp: Experience,
    /// Draw estimates from their posteriors (learning) or use their means (reports, tests).
    pub sample: bool,
    /// Dollars a minute of waiting is worth.
    pub minute: f64,
    /// Every decision, with its inputs and outcome, in order: what `harnesskit runs replay`
    /// re-derives to show the decisions follow from the record.
    pub log: Vec<Value>,
    rng: Rng,
}

struct Plan {
    w: Vec<f64>,
    /// Where to send a result up from each tier, and its value.
    up: Vec<Option<(usize, f64)>>,
}

impl Conductor {
    pub fn new(
        tiers: Vec<String>,
        judges: Vec<String>,
        value: f64,
        exp: Experience,
        seed: &str,
    ) -> Conductor {
        // With almost no record, decide on the priors' means: the ladder behaves predictably
        // (a check, then up) until there is something to learn from.
        let sample = exp.ladders >= 3;
        Conductor {
            tiers,
            judges,
            value,
            exp,
            sample,
            minute: 0.0,
            log: Vec::new(),
            rng: Rng::seeded(seed),
        }
    }

    /// Count waiting as cost: `minute` dollars a minute.
    pub fn with_minute(mut self, minute: f64) -> Conductor {
        self.minute = minute.max(0.0);
        self
    }

    /// A second run can check results of this kind (answers, not changes to the code).
    pub fn agree_possible(&self, harness: &str) -> bool {
        let (c, n) = self.exp.comparable;
        if n >= 3.0 {
            c / n >= 0.5
        } else {
            matches!(harness, "answer" | "locate" | "analyze")
        }
    }

    fn draw(&mut self, a: f64, b: f64) -> f64 {
        if self.sample {
            self.rng.beta(a, b)
        } else {
            a / (a + b)
        }
    }

    fn tier_params(&mut self) -> Vec<TierParams> {
        let tiers = self.tiers.clone();
        tiers
            .iter()
            .map(|m| {
                let s = self.exp.models.get(m).cloned().unwrap_or_default();
                let p0 = prior_right(m);
                let p = self.draw(s.right + PRIOR * p0, s.wrong + PRIOR * (1.0 - p0));
                // Outcome shares: a Dirichlet over strong / none / weak, drawn as two betas.
                let strong = self.draw(s.strong + 0.4, s.none + s.weak + 3.6);
                let none = self.draw(s.none + 0.4, s.weak + 3.2) * (1.0 - strong);
                // Waiting counts too: the mean minutes this model takes here, at the set price.
                let cost = (s.cost + 2.0 * prior_cost(m)) / (s.cost_n + 2.0)
                    + self.minute * (s.wall + 2.0 * prior_wall(m)) / (s.cost_n + 2.0) / 60.0;
                TierParams {
                    p,
                    strong,
                    none,
                    cost,
                    labeled: self.exp.labeled(m),
                }
            })
            .collect()
    }

    fn judge_params(&mut self, judge: &str, tier: usize, tp: &TierParams) -> JudgeParams {
        let model = self.tiers[tier].clone();
        let s = self
            .exp
            .judges
            .get(&format!("{judge}|{model}"))
            .cloned()
            .unwrap_or_default();
        let (pr, cw) = prior_judge(judge);
        let pass_right = self.draw(s.pass_right + PRIOR * pr, s.fail_right + PRIOR * (1.0 - pr));
        let catch_wrong = self.draw(s.fail_wrong + PRIOR * cw, s.pass_wrong + PRIOR * (1.0 - cw));
        let default_cost = if judge == "agree" {
            tp.cost
        } else {
            0.03 + self.minute * 0.5
        };
        let wall = if s.cost_n > 0.0 {
            self.minute * s.wall / s.cost_n / 60.0
        } else {
            0.0
        };
        JudgeParams {
            pass_right,
            catch_wrong,
            cost: (s.cost + 2.0 * default_cost) / (s.cost_n + 2.0) + wall,
        }
    }

    /// The highest tier above `t` the ladder may jump to: it never skips a model it knows too
    /// little about on this kind of task.
    fn reach(tp: &[TierParams], t: usize) -> usize {
        (t + 1..tp.len())
            .find(|&u| tp[u].labeled < KNOWN_TO_SKIP)
            .unwrap_or(tp.len() - 1)
    }

    /// Value of each tier, solved backwards: `w[t]` is what running tier `t` is worth.
    fn plan(
        &mut self,
        tp: &[TierParams],
        jp: &BTreeMap<(String, usize), JudgeParams>,
    ) -> (Plan, Vec<BTreeMap<String, f64>>) {
        let n = tp.len();
        let v = self.value;
        let mut w: Vec<f64> = vec![0.0; n];
        let mut up = vec![None; n];
        let mut options = vec![BTreeMap::new(); n];
        for t in (0..n).rev() {
            let last = t + 1 == n;
            let esc = if last {
                None
            } else {
                (t + 1..=Self::reach(tp, t))
                    .map(|u| (u, w[u]))
                    .max_by(|a, b| a.1.total_cmp(&b.1))
            };
            up[t] = esc;
            let p = tp[t].p;
            let mut opts: BTreeMap<String, f64> = BTreeMap::new();
            if last {
                opts.insert("keep".into(), v * p);
            } else {
                let e = esc.map(|x| x.1).unwrap_or(0.0);
                if tp[t].labeled >= KNOWN_TO_ACCEPT || !jp.keys().any(|(_, tier)| *tier == t) {
                    opts.insert("accept".into(), v * p);
                }
                opts.insert("escalate".into(), e);
                for ((j, tier), q) in jp {
                    if *tier != t {
                        continue;
                    }
                    let fail = p * (1.0 - q.pass_right) + (1.0 - p) * q.catch_wrong;
                    opts.insert(
                        format!("check:{j}"),
                        -q.cost + v * p * q.pass_right + fail * e,
                    );
                }
            }
            let d = opts.values().cloned().fold(f64::MIN, f64::max);
            let e_none = esc.map(|x| x.1).unwrap_or(0.0);
            w[t] = -tp[t].cost
                + tp[t].none * e_none
                + tp[t].strong * v
                + (1.0 - tp[t].none - tp[t].strong) * d;
            options[t] = opts;
        }
        (Plan { w, up }, options)
    }

    fn params(
        &mut self,
        harness: &str,
        eligible: Option<(usize, &[String])>,
    ) -> (Vec<TierParams>, BTreeMap<(String, usize), JudgeParams>) {
        let tp = self.tier_params();
        let mut jp = BTreeMap::new();
        let agree = self.agree_possible(harness);
        let judges = self.judges.clone();
        for (t, tpt) in tp.iter().enumerate().take(tp.len().saturating_sub(1)) {
            for j in &judges {
                let ok = match eligible {
                    Some((at, list)) if at == t => list.contains(j),
                    _ => j != "agree" || agree,
                };
                if ok {
                    let q = self.judge_params(j, t, tpt);
                    jp.insert((j.clone(), t), q);
                }
            }
        }
        (tp, jp)
    }

    /// The tier to start at.
    pub fn start(&mut self, harness: &str) -> Decision {
        let (tp, jp) = self.params(harness, None);
        let (plan, _) = self.plan(&tp, &jp);
        // Never skip a model with too little record on this kind of task.
        let limit = (0..tp.len())
            .find(|&t| tp[t].labeled < KNOWN_TO_SKIP)
            .unwrap_or(tp.len() - 1);
        let s = (0..=limit)
            .max_by(|a, b| plan.w[*a].total_cmp(&plan.w[*b]).then(b.cmp(a)))
            .unwrap_or(0);
        let values: BTreeMap<String, f64> = self
            .tiers
            .iter()
            .zip(&plan.w)
            .map(|(m, x)| (format!("start:{m}"), round(*x)))
            .collect();
        let why = if s == 0 {
            String::new()
        } else {
            let m = &self.tiers[0];
            let st = self.exp.models.get(m).cloned().unwrap_or_default();
            format!(
                "started at {}: on {} earlier tasks of this kind ({} like this one), {} was right on {:.0}% of its unproven results; starting higher is worth more at ${:.2} a right result",
                self.tiers[s],
                self.exp.ladders,
                self.exp.similar,
                m,
                100.0 * st.right / (st.right + st.wrong).max(1e-9),
                self.value
            )
        };
        let d = Decision {
            action: Action::Escalate(s),
            why,
            values,
        };
        self.log.push(
            json!({ "call": "start", "harness": harness, "action": d.action, "values": d.values }),
        );
        d
    }

    /// What to do with an unproven result from tier `t`; `eligible` are the checks this result
    /// allows.
    pub fn after_weak(&mut self, harness: &str, t: usize, eligible: &[String]) -> Decision {
        let (tp, jp) = self.params(harness, Some((t, eligible)));
        let (plan, options) = self.plan(&tp, &jp);
        let opts = &options[t];
        let (best, _) = opts
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(k, v)| (k.clone(), *v))
            .unwrap_or(("accept".into(), 0.0));
        let action = if let Some(j) = best.strip_prefix("check:") {
            Action::Check(j.to_string())
        } else if best == "escalate" {
            Action::Escalate(plan.up[t].map(|x| x.0).unwrap_or(t + 1))
        } else {
            Action::Accept
        };
        let m = &self.tiers[t];
        let st = self.exp.models.get(m).cloned().unwrap_or_default();
        let known = st.right + st.wrong;
        let record = if st.labeled_n >= 1.0 {
            format!(
                "{m} was right on {:.0}% of its {:.0} labeled unproven results on this kind of task (similar tasks weigh more)",
                100.0 * st.right / known.max(1e-9),
                st.labeled_n
            )
        } else {
            format!("no labeled results of {m} on this kind of task yet")
        };
        let ranked = {
            let mut v: Vec<_> = opts.iter().collect();
            v.sort_by(|a, b| b.1.total_cmp(a.1));
            v.iter()
                .map(|(k, x)| format!("{k} {:.2}", x))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let d = Decision {
            action,
            why: format!("{record}; expected value: {ranked}"),
            values: opts.iter().map(|(k, v)| (k.clone(), round(*v))).collect(),
        };
        self.log.push(json!({ "call": "after_weak", "harness": harness, "tier": t, "eligible": eligible, "action": d.action, "values": d.values }));
        d
    }

    /// Where to send a result that failed (no result, rejected, or a failed check) from tier `t`.
    pub fn after_fail(&mut self, harness: &str, t: usize) -> usize {
        match self.after_fail_with(harness, t, false, 0.0).0 {
            FailAction::Up(u) => u,
            FailAction::Retry => t + 1,
        }
    }

    /// After a failure at tier `t`: send it up, or (when `can_retry`) let the same model try once
    /// more with advice that costs `advice_cost`. A retry is worth its own record: how often a
    /// second try with advice was right for this model on this kind of task (CodeRescue's
    /// "reflect before you escalate").
    pub fn after_fail_with(
        &mut self,
        harness: &str,
        t: usize,
        can_retry: bool,
        advice_cost: f64,
    ) -> (FailAction, BTreeMap<String, f64>) {
        let (tp, jp) = self.params(harness, None);
        let (plan, _) = self.plan(&tp, &jp);
        let up = plan.up[t];
        let mut values = BTreeMap::new();
        if let Some((u, v)) = up {
            values.insert(format!("up:{}", self.tiers[u]), round(v));
        }
        let mut action = FailAction::Up(up.map(|x| x.0).unwrap_or(t + 1));
        // Retries are tried only once a kind of task has a record (three ladders): until then a
        // failure goes up, as the fixed ladder did.
        if can_retry && t + 1 < self.tiers.len() && self.exp.ladders >= 3 {
            let m = self.tiers[t].clone();
            let (r, w) = self.exp.retries.get(&m).cloned().unwrap_or_default();
            let p0 = prior_right(&m) * 0.6;
            let p_retry = self.draw(r + PRIOR * p0, w + PRIOR * (1.0 - p0));
            let mut tp2 = tp.clone();
            tp2[t].p = p_retry;
            let (plan2, _) = self.plan(&tp2, &jp);
            let retry = plan2.w[t] - advice_cost;
            values.insert("retry".into(), round(retry));
            if retry > up.map(|x| x.1).unwrap_or(f64::MIN) {
                action = FailAction::Retry;
            }
        }
        self.log.push(json!({ "call": "after_fail", "harness": harness, "tier": t, "can_retry": can_retry, "advice_cost": advice_cost, "action": action, "values": values }));
        (action, values)
    }

    /// Audit an accepted result (send it up anyway)? Returns the audit's probability when it
    /// should be audited. Checks with few labeled passes are audited at the full rate.
    pub fn audit(&mut self, t: usize, judge: Option<&str>, rate: f64) -> Option<f64> {
        if t + 1 >= self.tiers.len() || rate <= 0.0 {
            return None;
        }
        let key = format!("{}|{}", judge.unwrap_or("none"), self.tiers[t]);
        let labeled = self
            .exp
            .judges
            .get(&key)
            .map(|j| j.passes_labeled)
            .unwrap_or(0.0);
        let r = if labeled < 10.0 { rate } else { rate / 4.0 }.min(1.0);
        let out = (self.rng.unit() < r).then_some(r);
        self.log.push(
            json!({ "call": "audit", "tier": t, "judge": judge, "rate": rate, "result": out }),
        );
        out
    }

    /// Re-derive a ladder's decisions from its log (same record, same seed) and say which, if
    /// any, came out differently.
    pub fn replay(&mut self, log: &[Value]) -> Vec<String> {
        let mut diverged = Vec::new();
        for (i, e) in log.iter().enumerate() {
            let h = e["harness"].as_str().unwrap_or("").to_string();
            let t = e["tier"].as_u64().unwrap_or(0) as usize;
            let got: Value = match e["call"].as_str().unwrap_or("") {
                "start" => serde_json::to_value(self.start(&h).action).unwrap_or_default(),
                "after_weak" => {
                    let el: Vec<String> = e["eligible"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    serde_json::to_value(self.after_weak(&h, t, &el).action).unwrap_or_default()
                }
                "after_fail" => serde_json::to_value(
                    self.after_fail_with(
                        &h,
                        t,
                        e["can_retry"].as_bool().unwrap_or(false),
                        e["advice_cost"].as_f64().unwrap_or(0.0),
                    )
                    .0,
                )
                .unwrap_or_default(),
                "audit" => {
                    json!(self.audit(t, e["judge"].as_str(), e["rate"].as_f64().unwrap_or(0.0)))
                }
                other => {
                    diverged.push(format!("decision {}: unknown call {other}", i + 1));
                    continue;
                }
            };
            let want = if e["call"] == "audit" {
                e["result"].clone()
            } else {
                e["action"].clone()
            };
            if got != want {
                diverged.push(format!(
                    "decision {} ({}): recorded {want}, re-derived {got}",
                    i + 1,
                    e["call"].as_str().unwrap_or("")
                ));
            }
        }
        diverged
    }
}

fn round(x: f64) -> f64 {
    (x * 1e4).round() / 1e4
}

// ---------------------------------------------------------------------------------------------
// Comparable results

fn norm(s: &str) -> String {
    let s = s.to_lowercase();
    // Citation markers and thousands separators are not part of an answer.
    let s = regex::Regex::new(r"\[p\d+(?:,\s*p\d+)*\]")
        .map(|r| r.replace_all(&s, " ").to_string())
        .unwrap_or(s);
    let s = regex::Regex::new(r"(\d),(\d)")
        .map(|r| r.replace_all(&s, "$1$2").to_string())
        .unwrap_or(s);
    let s: String = s
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    s.split_whitespace()
        .filter(|w| !matches!(*w, "a" | "an" | "the"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A submission in a form two attempts can be compared by: the answer, or the first file named.
pub fn fingerprint(submission: &Value) -> Option<String> {
    for k in ["answer", "value", "result"] {
        match &submission[k] {
            Value::String(s) if !s.trim().is_empty() => return Some(format!("a:{}", norm(s))),
            Value::Number(n) => return Some(format!("a:{n}")),
            _ => {}
        }
    }
    if let Some(f) = submission["files"].as_array().and_then(|a| a.first()) {
        let f = f
            .as_str()
            .map(String::from)
            .or_else(|| f["path"].as_str().map(String::from))?;
        return Some(format!("f:{}", f.trim().trim_start_matches("./")));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Lessons

pub const LESSON_TAG: &str = "lesson:ladder";

/// The `LESSON:` line a model that fixed an earlier attempt ends with.
pub fn lesson_line(text: &str) -> Option<String> {
    text.lines().rev().find_map(|l| {
        let l = l.trim().trim_start_matches(['*', '-', '>', ' ']);
        let rest = l
            .strip_prefix("LESSON:")
            .or_else(|| l.strip_prefix("Lesson:"))
            .or_else(|| l.strip_prefix("**LESSON:**"))?;
        let t = rest.trim().trim_matches('*').trim();
        (t.len() >= 12).then(|| clip(t, 400))
    })
}

fn clip(s: &str, n: usize) -> String {
    if s.len() <= n {
        return s.to_string();
    }
    let mut cut = n;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s[..cut].to_string()
}

/// Lessons earlier escalations left for tasks like this one: (memory id, text).
pub fn lessons_for(mem: &mut Memory, harness: &str, task: &str, k: usize) -> Vec<(String, String)> {
    let _ = mem.sync();
    mem.search(
        &SearchOptions {
            query: task.into(),
            k,
            tags: vec![LESSON_TAG.into(), format!("harness:{harness}")],
            exclude_stale: true,
            ..Default::default()
        },
        None,
    )
    .map(|r| {
        r.hits
            .iter()
            .map(|h| (h.id.clone(), h.text.clone()))
            .collect()
    })
    .unwrap_or_default()
}

/// Keep a lesson a stronger model wrote after fixing a cheaper one's result.
pub fn save_lesson(
    mem: &mut Memory,
    harness: &str,
    text: &str,
    ladder: &str,
    by: &str,
    corrected: &str,
    files: &[String],
) -> Option<String> {
    let draft = json!({
        "kind": "procedure",
        "text": text,
        "tags": [LESSON_TAG, format!("harness:{harness}")],
        "session": ladder,
        "anchors": files.iter().map(|f| json!({ "path": f })).collect::<Vec<_>>(),
        "provenance": { "run_id": ladder, "source": "agent", "evidence": [format!("ladder:{ladder}"), format!("model:{by}"), format!("corrected:{corrected}")] },
    });
    let d: Draft = serde_json::from_value(draft).ok()?;
    let r = mem.remember(vec![d], None, now_ms()).ok()?;
    r.results.first().and_then(|w| w.id.clone())
}

// ---------------------------------------------------------------------------------------------
// The report

/// What the conductor has learned for one kind of task, and what it would do now.
pub fn report(
    rows: &[Exp],
    harness: &str,
    tiers: &[String],
    judges: &[String],
    value: f64,
) -> Value {
    let exp = Experience::from_rows(rows, "");
    let mut c = Conductor::new(tiers.to_vec(), judges.to_vec(), value, exp, "report");
    c.sample = false;
    let start = c.start(harness);
    let models: Vec<Value> = tiers
        .iter()
        .map(|m| {
            let s = c.exp.models.get(m).cloned().unwrap_or_default();
            let known = s.right + s.wrong;
            json!({
                "model": m, "attempts": s.attempts, "tests_proved": s.strong, "no_result": s.none,
                "unproven_labeled": round(known), "unproven_right": if known > 0.0 { Some(round(s.right / known)) } else { None },
                "mean_cost_usd": if s.cost_n > 0.0 { Some(round(s.cost / s.cost_n)) } else { None },
            })
        })
        .collect();
    let checks: Vec<Value> = c
        .exp
        .judges
        .iter()
        .map(|(k, j)| {
            let (judge, model) = k.split_once('|').unwrap_or((k, ""));
            let r = j.pass_right + j.fail_right;
            let w = j.pass_wrong + j.fail_wrong;
            json!({
                "check": judge, "model": model, "runs": j.runs,
                "passes_right": if r > 0.0 { Some(round(j.pass_right / r)) } else { None },
                "catches_wrong": if w > 0.0 { Some(round(j.fail_wrong / w)) } else { None },
                "labeled_right": round(r), "labeled_wrong": round(w),
                "mean_cost_usd": if j.cost_n > 0.0 { Some(round(j.cost / j.cost_n)) } else { None },
            })
        })
        .collect();
    let first_check = c.after_weak(harness, start_tier(&start), judges);
    json!({
        "harness": harness, "ladders": c.exp.ladders, "models": models, "checks": checks,
        "would_start_at": tiers[start_tier(&start)], "start_values": start.values,
        "first_unproven_result": first_check.action, "first_values": first_check.values,
    })
}

fn start_tier(d: &Decision) -> usize {
    match d.action {
        Action::Escalate(s) => s,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        ladder: &str,
        model: &str,
        evidence: &str,
        judge: Option<&str>,
        verdict: Option<bool>,
        label: Option<bool>,
    ) -> Exp {
        Exp {
            ladder: ladder.into(),
            harness: "locate".into(),
            task: format!("find the file for issue {ladder}"),
            model: model.into(),
            evidence: evidence.into(),
            judge: judge.map(String::from),
            verdict,
            action: if judge.is_some() {
                "check".into()
            } else {
                "accept".into()
            },
            propensity: 1.0,
            comparable: true,
            label,
            cost: if model.contains("haiku") { 0.01 } else { 0.1 },
            judge_cost: if judge == Some("review") { 0.03 } else { 0.01 },
            ..Default::default()
        }
    }

    fn tiers() -> Vec<String> {
        vec!["haiku".into(), "sonnet".into(), "opus".into()]
    }

    #[test]
    fn answers_are_compared_without_articles_citations_or_separators() {
        assert_eq!(
            fingerprint(&json!({ "answer": "The Dutch East Indies [P2, P5]." })),
            fingerprint(&json!({ "answer": "dutch east indies" }))
        );
        assert_eq!(
            fingerprint(&json!({ "answer": "1,000 people" })).unwrap(),
            "a:1000 people"
        );
        assert_eq!(
            fingerprint(&json!({ "files": ["./src/a.py", "b.py"] })).unwrap(),
            "f:src/a.py"
        );
        assert!(fingerprint(&json!({ "summary": "fixed it" })).is_none());
    }

    #[test]
    fn attempts_are_labeled_by_what_the_next_model_did() {
        let step = |tier: usize, evidence: &str, answer: Option<&str>| Exp {
            tier,
            evidence: evidence.into(),
            answer: answer.map(String::from),
            ..Default::default()
        };
        let mut s = vec![step(0, "weak", Some("a:x")), step(1, "weak", Some("a:x"))];
        label(&mut s);
        assert_eq!(s[0].label, Some(true), "the next model agreed");
        assert_eq!(s[1].label, None, "nothing came after it");
        let mut s = vec![
            step(0, "weak", Some("a:x")),
            step(1, "strong", Some("t:1")),
            step(2, "none", None),
        ];
        label(&mut s);
        assert_eq!(
            (s[0].label, s[1].label, s[2].label),
            (Some(false), Some(true), Some(false))
        );
        // A second try by the same model is not a second opinion: the first attempt is judged
        // by the next stronger model, or by a later attempt that tests proved.
        let mut s = vec![
            step(0, "weak", Some("a:x")),
            step(0, "weak", Some("a:x")),
            step(1, "weak", Some("a:y")),
        ];
        label(&mut s);
        assert_eq!((s[0].label, s[1].label), (Some(false), Some(false)));
    }

    #[test]
    fn code_is_labeled_by_how_much_of_the_change_the_next_model_rewrote() {
        let set = |xs: &[&str]| -> BTreeSet<String> { xs.iter().map(|x| x.to_string()).collect() };
        let fix = set(&[
            "-    s += price",
            "+    s += price * qty",
            "+    # quantity counts",
            "+def tax(x):",
            "+    return x * 1.2",
        ]);
        let code = |h: &str| Exp {
            evidence: "weak".into(),
            answer: Some(format!("t:{h}")),
            ..Default::default()
        };
        let up = |mut e: Exp| {
            e.tier = 1;
            e
        };
        // Kept as it was.
        let mut s = vec![code("a"), up(code("a"))];
        label_with(&mut s, &[Some(fix.clone()), Some(fix.clone())]);
        assert_eq!(s[0].label, Some(true));
        // One line changed: perhaps cosmetic, perhaps the fix that made it work. Nothing learned.
        let tweak = set(&[
            "-    s += price",
            "+    s += price * qty",
            "+    # quantity matters",
            "+def tax(x):",
            "+    return x * 1.2",
        ]);
        let mut s = vec![code("a"), up(code("b"))];
        label_with(&mut s, &[Some(fix.clone()), Some(tweak)]);
        assert_eq!(s[0].label, None);
        // Rewritten.
        let other = set(&[
            "-    s += price",
            "+    s = sum(p * q for p, q in items)",
            "+    return s",
        ]);
        let mut s = vec![code("a"), up(code("c"))];
        label_with(&mut s, &[Some(fix), Some(other)]);
        assert_eq!(s[0].label, Some(false));
        assert!(s[0].label_source.as_deref().unwrap().contains("rewrote"));
    }

    #[test]
    fn audited_passes_count_for_the_passes_that_were_not_audited() {
        let mut a = row(
            "l1",
            "haiku",
            "weak",
            Some("review"),
            Some(true),
            Some(false),
        );
        a.audited = true;
        a.propensity = 0.25;
        let e = Experience::from_rows(&[a], "");
        assert_eq!(e.models["haiku"].wrong, 4.0);
        assert_eq!(e.judges["review|haiku"].pass_wrong, 4.0);
    }

    #[test]
    fn a_new_kind_of_task_starts_at_the_cheapest_model_and_checks_its_results() {
        let mut c = Conductor::new(
            tiers(),
            vec!["agree".into(), "review".into()],
            1.0,
            Experience::default(),
            "t",
        );
        c.sample = false;
        assert_eq!(c.start("locate").action, Action::Escalate(0));
        let d = c.after_weak("locate", 0, &["agree".into(), "review".into()]);
        assert!(matches!(d.action, Action::Check(_)), "{d:?}");
        assert!(
            !d.values.contains_key("accept"),
            "too little record to accept unchecked: {d:?}"
        );
    }

    #[test]
    fn a_review_that_keeps_rejecting_right_results_gives_way_to_a_cheaper_check() {
        // Triage-like: Haiku is usually right; the reviewer rejects half of its right answers
        // (the next model then gives the same file); two Haiku runs agreeing are reliable.
        let mut rows = Vec::new();
        for i in 0..12 {
            let l = format!("r{i}");
            rows.push(row(
                &l,
                "haiku",
                "weak",
                Some("review"),
                Some(i % 2 == 0),
                Some(true),
            ));
        }
        for i in 0..2 {
            rows.push(row(
                &format!("w{i}"),
                "haiku",
                "weak",
                Some("review"),
                Some(false),
                Some(false),
            ));
        }
        for i in 0..8 {
            let mut r = row(
                &format!("a{i}"),
                "haiku",
                "weak",
                Some("agree"),
                Some(i != 7),
                Some(i != 7),
            );
            r.audited = i != 7;
            r.propensity = 0.5;
            rows.push(r);
        }
        let mut c = Conductor::new(
            tiers(),
            vec!["agree".into(), "review".into()],
            1.0,
            Experience::from_rows(&rows, ""),
            "t",
        );
        c.sample = false;
        let d = c.after_weak("locate", 0, &["agree".into(), "review".into()]);
        assert_ne!(d.action, Action::Check("review".into()), "{d:?}");
        assert!(d.values["check:review"] < d.values["check:agree"], "{d:?}");
    }

    #[test]
    fn a_kind_of_task_the_cheap_model_keeps_getting_wrong_starts_higher() {
        let mut rows = Vec::new();
        for i in 0..10 {
            let l = format!("c{i}");
            rows.push(row(
                &l,
                "haiku",
                "weak",
                Some("review"),
                Some(false),
                Some(false),
            ));
            rows.push(row(&l, "sonnet", "strong", None, None, Some(true)));
        }
        let mut c = Conductor::new(
            tiers(),
            vec!["review".into()],
            1.0,
            Experience::from_rows(&rows, ""),
            "t",
        );
        c.sample = false;
        let d = c.start("solve");
        assert_eq!(d.action, Action::Escalate(1), "{d:?}");
        assert!(d.why.contains("started at sonnet"), "{}", d.why);
    }

    #[test]
    fn waiting_counts_as_cost_when_the_person_says_time_matters() {
        let mut rows = Vec::new();
        for i in 0..6 {
            let mut r = row(
                &format!("r{i}"),
                "haiku",
                "weak",
                Some("review"),
                Some(true),
                Some(true),
            );
            r.wall_s = 20.0;
            r.judge_wall_s = 60.0;
            rows.push(r);
        }
        let value_of_review = |minute: f64| {
            let mut c = Conductor::new(
                tiers(),
                vec!["review".into()],
                1.0,
                Experience::from_rows(&rows, ""),
                "t",
            )
            .with_minute(minute);
            c.sample = false;
            c.after_weak("locate", 0, &["review".into()]).values["check:review"]
        };
        // A minute-long review costs a dollar more when a minute is worth a dollar.
        assert!(
            value_of_review(0.0) - value_of_review(1.0) > 0.8,
            "{} {}",
            value_of_review(0.0),
            value_of_review(1.0)
        );
    }

    #[test]
    fn similar_earlier_tasks_count_more() {
        let mut a = row(
            "l1",
            "haiku",
            "weak",
            Some("review"),
            Some(false),
            Some(false),
        );
        a.task = "rounding of refunds in billing totals".into();
        let mut b = row(
            "l2",
            "haiku",
            "weak",
            Some("review"),
            Some(false),
            Some(true),
        );
        b.task = "rename the logger module".into();
        let e = Experience::from_rows(&[a, b], "fix the rounding of refunds in billing totals");
        assert!(
            e.models["haiku"].wrong > 2.0 * e.models["haiku"].right,
            "{:?}",
            e.models["haiku"]
        );
        assert_eq!(e.similar, 1);
    }

    #[test]
    fn draws_follow_the_posterior() {
        let mut r = Rng::seeded("x");
        let n = 4000;
        let mean: f64 = (0..n).map(|_| r.beta(8.0, 2.0)).sum::<f64>() / n as f64;
        assert!((mean - 0.8).abs() < 0.02, "{mean}");
        let mut a = Rng::seeded("same");
        let mut b = Rng::seeded("same");
        assert_eq!(a.unit(), b.unit());
    }

    #[test]
    fn lessons_are_read_from_the_last_lesson_line() {
        assert_eq!(
            lesson_line("Fixed it.\n\n**LESSON:** Check each hop's entity against the passage before answering.").unwrap(),
            "Check each hop's entity against the passage before answering."
        );
        assert!(lesson_line("no lesson here").is_none());
        assert!(lesson_line("LESSON: short").is_none());
    }
}
