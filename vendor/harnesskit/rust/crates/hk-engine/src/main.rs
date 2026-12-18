//! `hk-engine`: the HarnessKit context engine and memory engine as a process.
//!
//! - `hk-engine serve` (default): JSON-RPC 2.0 over stdio for harnesses (protocol `hk-engine/1`).
//! - `hk-engine mcp`: an MCP server over stdio for host agents.
//! - `hk-engine index | locate | map | symbol | slice | pack | memory …`: one-shot commands for
//!   scripts, CI and people.
//!
//! stdout carries only protocol messages or command output; diagnostics go to stderr.

#![forbid(unsafe_code)]

mod mcp;
mod protocol;
mod rpc;
mod service;

use clap::{Args, Parser, Subcommand, ValueEnum};
use hk_context::{Engine, EngineConfig, LocateOptions, SliceForm};
use serde_json::{json, Value};
use service::{Service, Settings};
use std::io::{self, BufReader, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

#[derive(Parser)]
#[command(
    name = "hk-engine",
    version,
    about = "HarnessKit engine: deterministic code context and project memory over JSON-RPC, MCP or the command line"
)]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Args, Clone)]
struct Common {
    /// Workspace root.
    #[arg(long, global = true, default_value = ".")]
    root: PathBuf,
    /// Do not read or write the code index or memory under .harness/.
    #[arg(long, global = true)]
    no_persist: bool,
    /// Parser threads (default: all cores).
    #[arg(long, global = true)]
    threads: Option<usize>,
    /// Largest file to index, in bytes.
    #[arg(long, global = true, default_value_t = 2 * 1024 * 1024)]
    max_file_bytes: u64,
    /// Servers: minimum milliseconds between automatic refreshes before a query.
    #[arg(long, global = true, default_value_t = 1000)]
    refresh_interval_ms: u64,
}

#[derive(Subcommand)]
enum Command {
    /// JSON-RPC server on stdio for harnesses (the default).
    Serve,
    /// MCP server on stdio for host agents.
    Mcp,
    /// Build or refresh the index and print its stats as JSON.
    Index,
    /// Rank the files and units a query is about; prints JSON.
    Locate {
        #[command(flatten)]
        query: QueryArg,
        #[arg(long, default_value_t = 20)]
        max_files: usize,
        #[arg(long, default_value_t = 30)]
        max_units: usize,
    },
    /// Print a ranked outline for a query within a token budget.
    Map {
        #[command(flatten)]
        query: QueryArg,
        #[arg(long, default_value_t = 1000)]
        budget_tokens: usize,
        /// Print JSON instead of the outline text.
        #[arg(long)]
        json: bool,
    },
    /// Find definitions by name, qualname, dotted path or unit id; prints JSON.
    Symbol {
        name: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Print a unit's text in the given form.
    Slice {
        id: String,
        #[arg(long, value_enum, default_value_t = Form::Body)]
        form: Form,
        #[arg(long)]
        max_tokens: Option<usize>,
    },
    /// Print code and memory for a task within a token budget.
    Pack {
        #[command(flatten)]
        query: QueryArg,
        #[arg(long, default_value_t = 1500)]
        budget_tokens: usize,
        /// Print JSON instead of the text block.
        #[arg(long)]
        json: bool,
    },
    /// Project memory.
    #[command(subcommand)]
    Memory(MemoryCommand),
}

#[derive(Subcommand)]
enum MemoryCommand {
    /// Counts by kind, status and scope; prints JSON.
    Stats,
    /// Search memory; prints JSON.
    Search {
        #[command(flatten)]
        query: QueryArg,
        #[arg(long, default_value_t = 10)]
        k: usize,
        /// Include replaced values and expired items.
        #[arg(long)]
        history: bool,
    },
    /// List items (newest first), optionally by status; prints JSON.
    List {
        /// active, proposed, quarantined, retired or forgotten.
        #[arg(long)]
        status: Vec<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Accept or reject a proposed or quarantined item.
    Review {
        id: String,
        #[arg(long, conflicts_with = "reject", required_unless_present = "reject")]
        accept: bool,
        #[arg(long)]
        reject: bool,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Forget items by id (their text is removed from disk).
    Forget {
        ids: Vec<String>,
        #[arg(long, default_value = "forgotten on request")]
        reason: String,
    },
    /// Expire, promote, retire and re-anchor; prints the report as JSON.
    Consolidate,
}

#[derive(Args)]
struct QueryArg {
    /// The query text.
    #[arg(
        long,
        conflicts_with = "query_file",
        required_unless_present = "query_file"
    )]
    query: Option<String>,
    /// Read the query from a file (`-` for stdin).
    #[arg(long)]
    query_file: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Form {
    Name,
    Signature,
    Skeleton,
    Body,
    File,
}

impl From<Form> for SliceForm {
    fn from(f: Form) -> Self {
        match f {
            Form::Name => SliceForm::Name,
            Form::Signature => SliceForm::Signature,
            Form::Skeleton => SliceForm::Skeleton,
            Form::Body => SliceForm::Body,
            Form::File => SliceForm::File,
        }
    }
}

impl QueryArg {
    fn text(&self) -> io::Result<String> {
        match (&self.query, &self.query_file) {
            (Some(q), _) => Ok(q.clone()),
            (None, Some(p)) if p.as_os_str() == "-" => io::read_to_string(io::stdin()),
            (None, Some(p)) => std::fs::read_to_string(p),
            (None, None) => Ok(String::new()),
        }
    }
}

fn settings(c: &Common) -> Settings {
    Settings {
        root: c.root.clone(),
        persist: !c.no_persist,
        threads: c.threads,
        max_file_bytes: c.max_file_bytes,
        refresh_interval: Duration::from_millis(c.refresh_interval_ms),
    }
}

fn open(c: &Common) -> Result<Engine, String> {
    Engine::open(
        &c.root,
        EngineConfig {
            max_file_bytes: c.max_file_bytes,
            persist: !c.no_persist,
            threads: c.threads,
            ..EngineConfig::default()
        },
    )
    .map_err(|e| e.to_string())
}

/// Run one service method for a command; errors become messages.
fn call(c: &Common, method: &str, params: Value) -> Result<Value, String> {
    let mut s = Service::new(settings(c));
    s.call(method, params)
        .expect("known method")
        .map_err(|e| e.message)
}

fn print_json(v: &impl serde::Serialize) -> Result<(), String> {
    let mut out = io::stdout().lock();
    serde_json::to_writer_pretty(&mut out, v).map_err(|e| e.to_string())?;
    writeln!(out).map_err(|e| e.to_string())
}

fn run(cli: Cli) -> Result<(), String> {
    let c = &cli.common;
    if c.threads == Some(0) {
        return Err("--threads must be at least 1".into());
    }
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => rpc::run(
            settings(c),
            &mut BufReader::new(io::stdin().lock()),
            &mut io::stdout().lock(),
        )
        .map_err(|e| format!("stdio: {e}")),
        Command::Mcp => mcp::run(
            settings(c),
            &mut BufReader::new(io::stdin().lock()),
            &mut io::stdout().lock(),
        )
        .map_err(|e| format!("stdio: {e}")),
        Command::Index => print_json(&open(c)?.stats()),
        Command::Locate {
            query,
            max_files,
            max_units,
        } => {
            let q = query.text().map_err(|e| format!("query: {e}"))?;
            print_json(&open(c)?.locate(
                &q,
                &LocateOptions {
                    max_files,
                    max_units,
                },
            ))
        }
        Command::Map {
            query,
            budget_tokens,
            json,
        } => {
            let q = query.text().map_err(|e| format!("query: {e}"))?;
            let m = open(c)?.map(&q, budget_tokens);
            if json {
                print_json(&m)
            } else {
                print!("{}", m.text);
                Ok(())
            }
        }
        Command::Symbol { name, limit } => print_json(&open(c)?.symbol(&name, limit)),
        Command::Slice {
            id,
            form,
            max_tokens,
        } => {
            let s = open(c)?
                .slice(&id, form.into(), max_tokens)
                .map_err(|e| e.to_string())?;
            print!("{}", s.text);
            if !s.text.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        Command::Pack {
            query,
            budget_tokens,
            json,
        } => {
            let q = query.text().map_err(|e| format!("query: {e}"))?;
            let v = call(
                c,
                "context.pack",
                json!({"task": q, "budget_tokens": budget_tokens}),
            )?;
            if json {
                print_json(&v)
            } else {
                println!("{}", v["text"].as_str().unwrap_or(""));
                Ok(())
            }
        }
        Command::Memory(m) => match m {
            MemoryCommand::Stats => print_json(&call(c, "memory.stats", json!({}))?),
            MemoryCommand::Search { query, k, history } => {
                let q = query.text().map_err(|e| format!("query: {e}"))?;
                print_json(&call(
                    c,
                    "memory.search",
                    json!({"query": q, "k": k, "include_history": history}),
                )?)
            }
            MemoryCommand::List { status, limit } => print_json(&call(
                c,
                "memory.list",
                json!({"statuses": status, "limit": limit}),
            )?),
            MemoryCommand::Review {
                id,
                accept,
                reject: _,
                reason,
            } => print_json(&call(
                c,
                "memory.review",
                json!({"id": id, "accept": accept, "reason": reason}),
            )?),
            MemoryCommand::Forget { ids, reason } => print_json(&call(
                c,
                "memory.forget",
                json!({"ids": ids, "reason": reason}),
            )?),
            MemoryCommand::Consolidate => print_json(&call(c, "memory.consolidate", json!({}))?),
        },
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hk-engine: {e}");
            ExitCode::FAILURE
        }
    }
}
