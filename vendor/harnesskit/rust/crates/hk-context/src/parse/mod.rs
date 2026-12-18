//! Language parsers.
//!
//! A parser turns one file's bytes into [`ParsedFile`]: its units (the module first, then
//! classes, functions and methods in source order), the names each unit calls or derives from,
//! the words to index for each unit, and the file's imports. Parsers are pure: the same bytes
//! always give the same output, and they never touch the file system. Cross-file work (resolving
//! imports and names to units) happens in the engine, using [`LanguageParser::resolve_import`]
//! for the language-specific part.
//!
//! Adding a language means implementing [`LanguageParser`] (normally a tree-sitter grammar plus
//! a walk over its definition, call and import nodes) and registering it in [`Registry`].

pub mod generic;
pub mod python;

use crate::error::Result;
use crate::model::{Span, UnitKind};
use crate::text::for_each_term;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Everything the engine needs from one file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedFile {
    /// Units in source order; index 0 is always the module unit.
    pub units: Vec<ParsedUnit>,
    /// The file's distinct search terms; [`ParsedUnit::terms`] refer to them by index.
    pub vocab: Vec<String>,
    /// Import statements, in source order.
    pub imports: Vec<Import>,
    /// True when the parser met syntax errors. Units are still extracted from the valid parts.
    pub had_errors: bool,
}

/// One unit as a parser sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParsedUnit {
    /// What it is.
    pub kind: UnitKind,
    /// Dotted name within the file (`Class.method`); `<module>` for the module unit.
    pub qualname: String,
    /// Index of the enclosing unit in [`ParsedFile::units`] (None only for the module).
    pub parent: Option<u32>,
    /// Location in the file.
    pub span: Span,
    /// One-line signature (`def update(self, **kwargs)`, `class QuerySet(BaseQuerySet)`), or the
    /// path for the module unit.
    pub signature: String,
    /// First paragraph of the docstring (whitespace collapsed, at most 300 characters).
    pub doc: String,
    /// Search terms as (index into [`ParsedFile::vocab`], count), sorted by index.
    pub terms: Vec<(u32, u32)>,
    /// Names this unit calls (last segment of the callee: `foo` for `a.b.foo()`), deduplicated
    /// and sorted.
    pub calls: Vec<String>,
    /// Names of the base classes (classes only), in declaration order.
    pub bases: Vec<String>,
}

/// One import statement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Import {
    /// Module path as written, without leading dots (`django.db.models`, or empty for `from . import x`).
    pub module: String,
    /// Number of leading dots for relative imports (0 for absolute).
    pub level: u32,
    /// Names imported with `from m import a, b` (empty for `import m`).
    pub names: Vec<String>,
    /// Line of the statement (1-based).
    pub line: u32,
}

/// Builds a file's term table and per-unit term bags without allocating per occurrence.
#[derive(Debug, Default)]
pub struct Vocab {
    ids: HashMap<String, u32>,
    terms: Vec<String>,
}

impl Vocab {
    /// Add the terms of `text` to `bag`, `weight` times each.
    pub fn add(&mut self, text: &str, weight: u32, bag: &mut Vec<u32>) {
        let (ids, terms) = (&mut self.ids, &mut self.terms);
        for_each_term(text, |t| {
            let id = match ids.get(t) {
                Some(&id) => id,
                None => {
                    let id = terms.len() as u32;
                    ids.insert(t.to_owned(), id);
                    terms.push(t.to_owned());
                    id
                }
            };
            for _ in 0..weight {
                bag.push(id);
            }
        });
    }

    /// The term table, in index order.
    pub fn into_terms(self) -> Vec<String> {
        self.terms
    }
}

/// Collapse a bag of term indexes into sorted (index, count) pairs.
pub fn counts(mut bag: Vec<u32>) -> Vec<(u32, u32)> {
    bag.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::new();
    for id in bag {
        match out.last_mut() {
            Some((last, n)) if *last == id => *n += 1,
            _ => out.push((id, 1)),
        }
    }
    out
}

/// A language plugin.
pub trait LanguageParser: Send + Sync {
    /// Stable language id ("python"). Recorded in the index.
    fn id(&self) -> &'static str;

    /// Whether this parser handles the file at `path` (workspace-relative, `/`-separated).
    fn accepts(&self, path: &str) -> bool;

    /// Parse one file. `path` is used for module-level terms and signatures only.
    fn parse(&self, path: &str, source: &[u8]) -> Result<ParsedFile>;

    /// Workspace files an import may refer to, most specific first. `exists` answers whether a
    /// workspace-relative path is an indexed file of this language.
    fn resolve_import(
        &self,
        from_path: &str,
        import: &Import,
        exists: &dyn Fn(&str) -> bool,
    ) -> Vec<String>;

    /// Whether the file is a test (ranked after non-test code in results).
    fn is_test_path(&self, path: &str) -> bool;
}

/// The set of language parsers the engine uses, in priority order.
pub struct Registry {
    parsers: Vec<Box<dyn LanguageParser>>,
}

impl Default for Registry {
    fn default() -> Self {
        Registry {
            parsers: vec![
                Box::new(python::PythonParser),
                Box::new(generic::GenericParser),
            ],
        }
    }
}

impl Registry {
    /// An empty registry (for tests and custom builds).
    pub fn empty() -> Self {
        Registry {
            parsers: Vec::new(),
        }
    }

    /// Add a parser. Earlier parsers win when two accept the same path.
    pub fn register(&mut self, parser: Box<dyn LanguageParser>) {
        self.parsers.push(parser);
    }

    /// The parser for `path`, if any.
    pub fn for_path(&self, path: &str) -> Option<&dyn LanguageParser> {
        self.parsers
            .iter()
            .find(|p| p.accepts(path))
            .map(|p| p.as_ref())
    }

    /// The parser with this id, if registered.
    pub fn by_id(&self, id: &str) -> Option<&dyn LanguageParser> {
        self.parsers
            .iter()
            .find(|p| p.id() == id)
            .map(|p| p.as_ref())
    }

    /// Ids of the registered parsers.
    pub fn ids(&self) -> Vec<&'static str> {
        self.parsers.iter().map(|p| p.id()).collect()
    }
}
