//! # hk-kernel: the general harness engine
//!
//! A harness is everything around a model's decisions. This crate is that machinery with no
//! domain in it: a journaled loop that plans by the model's [`profile`], a [`context`] engine
//! that keeps the view inside the window without breaking prompt caches, [`memory`] policies,
//! [`control`] decisions (rules today, a learned policy tomorrow), an optional advisor model,
//! and [`verify`] checks that block only on objective evidence.
//!
//! A domain supplies an [`tool::Environment`] (the world and its actions), context providers
//! and checks; [`harness::Harness`] puts them together and [`agent::run`] drives a run.

#![forbid(unsafe_code)]

pub mod adapters;
pub mod agent;
pub mod context;
pub mod control;
pub mod harness;
pub mod hooks;
pub mod journal;
pub mod memory;
pub mod message;
pub mod model;
pub mod profile;
pub mod service;
pub mod tool;
pub mod verify;

pub use agent::{run, Outcome, RunOptions, RunResult};
pub use harness::{Budgets, ContextProvider, FinishSpec, Harness, Models};
pub use hooks::{Event, Hook, HookResult};
pub use message::{Message, Part, Role};
pub use model::{
    ModelAdapter, ModelError, ModelHandle, StepRequest, StepResult, Stop, ToolChoice, ToolSpec,
    Usage,
};
pub use profile::{CacheMode, ModelProfile, Tier};
pub use tool::{Environment, ToolDef, ToolOutput, ToolSet, Touch};
pub use verify::{Check, Support, Verdict};
