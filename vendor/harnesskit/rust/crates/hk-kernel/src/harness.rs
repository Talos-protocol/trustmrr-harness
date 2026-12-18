//! The harness definition: what a user (or a domain crate) puts together.

use crate::context::ContextOptions;
use crate::control::{Controller, RuleController};
use crate::hooks::Hook;
use crate::memory::{Lesson, MemoryPolicy, WorkingState};
use crate::model::ModelHandle;
use crate::tool::{Environment, NullEnvironment, ToolSet};
use crate::verify::{Check, Support};
use serde_json::Value;

/// The structured result that ends a run. Its schema is the finish tool's argument schema.
pub struct FinishSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
    /// Fix a submission's shape after generic coercion and before the schema check, for
    /// shapes models send often that are unambiguous for this harness.
    pub repair: Option<Box<dyn Fn(Value) -> Value>>,
}

impl FinishSpec {
    pub fn new(name: &str, description: &str, schema: Value) -> FinishSpec {
        FinishSpec {
            name: name.into(),
            description: description.into(),
            schema,
            repair: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Budgets {
    pub max_steps: usize,
    /// Prompt plus output tokens over the whole run.
    pub max_tokens: Option<u64>,
    pub max_wall_ms: Option<u64>,
    /// Submissions that may fail a hard check before the run stops retrying.
    pub max_attempts: usize,
    /// Advisor calls per run.
    pub max_consults: usize,
}

impl Default for Budgets {
    fn default() -> Self {
        Budgets {
            max_steps: 60,
            max_tokens: None,
            max_wall_ms: None,
            max_attempts: 4,
            max_consults: 3,
        }
    }
}

/// Context computed by code before the first step and placed in the first message, so the
/// model starts from what a search would have found instead of having to think of searching.
pub trait ContextProvider {
    fn name(&self) -> &str;
    fn pack(&mut self, task: &str, budget_tokens: usize) -> Option<String>;
    /// False for a provider that sizes itself (skills, recalled memory): it does not take a
    /// share of the budget the others split.
    fn budgeted(&self) -> bool {
        true
    }
}

/// A provider from a closure.
pub struct FnProvider<F: FnMut(&str, usize) -> Option<String>> {
    name: String,
    f: F,
}
impl<F: FnMut(&str, usize) -> Option<String>> FnProvider<F> {
    pub fn new(name: &str, f: F) -> Self {
        FnProvider {
            name: name.into(),
            f,
        }
    }
}
impl<F: FnMut(&str, usize) -> Option<String>> ContextProvider for FnProvider<F> {
    fn name(&self) -> &str {
        &self.name
    }
    fn pack(&mut self, task: &str, budget_tokens: usize) -> Option<String> {
        (self.f)(task, budget_tokens)
    }
}

/// Produces a result by code when the model produced none.
pub type FallbackFn = Box<dyn FnMut() -> Option<Value>>;
/// Puts the accepted result where it is expected; what it returns is recorded.
pub type LandFn = Box<dyn FnMut(&Value, Support) -> Result<Value, String>>;
/// Renders what an advisor needs to review a submission.
pub type ReviewFn = Box<dyn FnMut(&Value) -> String>;
/// Derives facts worth keeping across runs from an accepted result.
pub type LessonsFn = Box<dyn FnMut(&Value, Support) -> Vec<Lesson>>;

pub struct Harness {
    pub name: String,
    pub version: String,
    /// The system prompt: what the agent is and how the task is done. Stable for the run.
    pub instructions: String,
    pub env: Box<dyn Environment>,
    pub providers: Vec<Box<dyn ContextProvider>>,
    /// Tools besides the environment's.
    pub toolsets: Vec<Box<dyn ToolSet>>,
    /// None: the run ends when the model answers in text.
    pub finish: Option<FinishSpec>,
    pub checks: Vec<Box<dyn Check>>,
    /// Checks (`id`) or failure kinds (`id:kind`) whose failures are recorded but never block or retry.
    pub advisory: Vec<String>,
    /// Checks (`id`) whose pass proves the result is right (a test suite that now passes, a policy
    /// check on a refund, a level cleared), not just that nothing is visibly wrong. A model ladder
    /// accepts a proven result without a review.
    pub proof: Vec<String>,
    pub context: ContextOptions,
    pub memory: Box<dyn MemoryPolicy>,
    pub controller: Box<dyn Controller>,
    pub budgets: Budgets,
    /// A result computed by code when the model never produced one. A run should not end empty-handed.
    pub fallback: Option<FallbackFn>,
    /// Put the accepted result where it is expected (a file, a field, a short clean answer).
    /// What it returns is recorded in `run.finished`.
    pub land: Option<LandFn>,
    /// What an advisor needs to review a submission (a diff, the cited passages).
    pub review_material: Option<ReviewFn>,
    /// Facts worth keeping across runs, derived by code when the run ends.
    pub lessons: Option<LessonsFn>,
    /// Code run at fixed points of the run (see [`crate::hooks`]), in this order.
    pub hooks: Vec<Box<dyn Hook>>,
}

impl Harness {
    /// A harness with the defaults: no environment, working-state memory, rule controller.
    pub fn new(name: &str, instructions: &str) -> Harness {
        Harness {
            name: name.into(),
            version: "0.1.0".into(),
            instructions: instructions.into(),
            env: Box::new(NullEnvironment),
            providers: Vec::new(),
            toolsets: Vec::new(),
            finish: None,
            checks: Vec::new(),
            advisory: Vec::new(),
            proof: Vec::new(),
            context: ContextOptions::default(),
            memory: Box::new(WorkingState::new()),
            controller: Box::new(RuleController::default()),
            budgets: Budgets::default(),
            fallback: None,
            land: None,
            review_material: None,
            lessons: None,
            hooks: Vec::new(),
        }
    }

    pub fn env(mut self, env: impl Environment + 'static) -> Harness {
        self.env = Box::new(env);
        self
    }
    pub fn finish(mut self, spec: FinishSpec) -> Harness {
        self.finish = Some(spec);
        self
    }
    pub fn check(mut self, check: impl Check + 'static) -> Harness {
        self.checks.push(Box::new(check));
        self
    }
    pub fn provider(mut self, p: impl ContextProvider + 'static) -> Harness {
        self.providers.push(Box::new(p));
        self
    }
    pub fn toolset(mut self, t: impl ToolSet + 'static) -> Harness {
        self.toolsets.push(Box::new(t));
        self
    }
    pub fn memory(mut self, m: impl MemoryPolicy + 'static) -> Harness {
        self.memory = Box::new(m);
        self
    }
    pub fn controller(mut self, c: impl Controller + 'static) -> Harness {
        self.controller = Box::new(c);
        self
    }
    pub fn hook(mut self, h: impl Hook + 'static) -> Harness {
        self.hooks.push(Box::new(h));
        self
    }
    pub fn budgets(mut self, b: Budgets) -> Harness {
        self.budgets = b;
        self
    }
}

/// The models of a run: the one that does the work, and optionally a stronger one that
/// advises it at decision points.
pub struct Models {
    pub main: ModelHandle,
    pub advisor: Option<ModelHandle>,
}
