//! # hk-harness: harnesses on the kernel
//!
//! Three environments ([`workspace`], [`corpus`], [`data`]), five [`presets`] built from
//! them, and [`spec`]: a harness declared as JSON whose tools, checks and landing step are
//! commands in any language. The `hk-harness` binary runs any of them on a task.

pub mod board;
pub mod builder;
pub mod cli;
mod codex;
pub mod conductor;
pub mod config;
pub mod corpus;
pub mod data;
pub mod exec;
pub mod github;
pub mod guide;
pub mod hookcmd;
pub mod host;
pub mod install;
pub mod kit;
pub mod ladder;
pub mod launch;
pub mod lessons;
pub mod mcp;
pub mod policy;
pub mod presets;
mod report;
pub mod sandbox;
pub mod server;
pub mod session;
pub mod shared;
pub mod skills;
pub mod spec;
pub mod team;
pub mod testing;
pub mod web;
pub mod workspace;
