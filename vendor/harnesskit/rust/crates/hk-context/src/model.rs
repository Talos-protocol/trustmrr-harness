//! The engine's data model: units, spans and edges.
//!
//! A **unit** is the smallest piece of source the engine indexes and returns: a module (the
//! file itself), a class, a function or a method. Its public id is `"<path>::<qualname>"`, with
//! `<module>` as the qualname of the file-level unit, e.g. `"django/db/models/query.py::QuerySet.update"`.

use serde::{Deserialize, Serialize};
use std::fmt;

/// The qualname of a file-level unit.
pub const MODULE_NAME: &str = "<module>";

/// Kinds of units. Language parsers map their syntax onto these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    /// A whole file.
    Module,
    /// A class (or the language's equivalent type definition).
    Class,
    /// A free function, or a function nested in another function.
    Function,
    /// A function defined directly in a class body.
    Method,
}

impl UnitKind {
    /// Stable lowercase name, as used in the protocol.
    pub fn as_str(self) -> &'static str {
        match self {
            UnitKind::Module => "module",
            UnitKind::Class => "class",
            UnitKind::Function => "function",
            UnitKind::Method => "method",
        }
    }
}

impl fmt::Display for UnitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where a unit lives in its file. Lines are 1-based and inclusive; bytes are a half-open range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    /// First line (1-based).
    pub start_line: u32,
    /// Last line (1-based, inclusive).
    pub end_line: u32,
    /// First byte (0-based).
    pub start_byte: u32,
    /// One past the last byte.
    pub end_byte: u32,
}

/// Relations between units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// A module contains a class or function; a class contains its methods.
    Contains,
    /// A module imports another module of the workspace.
    Imports,
    /// A unit calls a function or method with this name (resolved by name).
    Calls,
    /// A class derives from another class (resolved by name).
    Inherits,
}

impl EdgeKind {
    /// All edge kinds, in protocol order.
    pub const ALL: [EdgeKind; 4] = [
        EdgeKind::Contains,
        EdgeKind::Imports,
        EdgeKind::Calls,
        EdgeKind::Inherits,
    ];

    /// Stable lowercase name, as used in the protocol.
    pub fn as_str(self) -> &'static str {
        match self {
            EdgeKind::Contains => "contains",
            EdgeKind::Imports => "imports",
            EdgeKind::Calls => "calls",
            EdgeKind::Inherits => "inherits",
        }
    }

    /// Weight of the edge in the ranking graph (the reverse direction gets half).
    pub(crate) fn base_weight(self) -> f64 {
        match self {
            EdgeKind::Contains | EdgeKind::Calls | EdgeKind::Inherits => 1.0,
            EdgeKind::Imports => 0.5,
        }
    }
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The public id of a unit.
pub fn unit_id(path: &str, qualname: &str) -> String {
    format!("{path}::{qualname}")
}

/// Split a public unit id into `(path, qualname)`.
pub fn split_unit_id(id: &str) -> Option<(&str, &str)> {
    let i = id.rfind("::")?;
    let (p, q) = (&id[..i], &id[i + 2..]);
    (!p.is_empty() && !q.is_empty()).then_some((p, q))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_ids_round_trip() {
        let id = unit_id("pkg/mod.py", "Class.method");
        assert_eq!(id, "pkg/mod.py::Class.method");
        assert_eq!(split_unit_id(&id), Some(("pkg/mod.py", "Class.method")));
        assert_eq!(
            split_unit_id("pkg/mod.py::<module>"),
            Some(("pkg/mod.py", "<module>"))
        );
        assert_eq!(split_unit_id("nope"), None);
        assert_eq!(split_unit_id("::x"), None);
    }
}
