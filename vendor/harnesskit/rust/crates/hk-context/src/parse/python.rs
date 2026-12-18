//! Python parser (tree-sitter-python).
//!
//! Units: the module, every class and function, and methods (functions directly in a class
//! body). Definitions inside control flow (`if`, `try`, `with`, ...) are found too; definitions
//! inside a function body are nested functions of that function. Qualnames join enclosing
//! definitions with dots, so `class A: def f(): def g()` yields `A`, `A.f`, `A.f.g`.
//!
//! Calls and bases are recorded by their last name segment (`b.c()` calls `c`), which the engine
//! resolves against definitions by name. Imports keep their relative level and imported names so
//! `from ..pkg import mod` can be resolved to a file.

use super::{counts, Import, LanguageParser, ParsedFile, ParsedUnit, Vocab};
use crate::error::{Error, Result};
use crate::model::{Span, UnitKind, MODULE_NAME};
use regex::Regex;
use std::cell::RefCell;
use std::sync::LazyLock;
use tree_sitter::{Node, Parser};

/// Bytes of a definition's source used as search terms (beyond this, long bodies add noise).
const BODY_TERM_BYTES: usize = 6000;
/// Longest signature kept.
const SIGNATURE_CHARS: usize = 240;
/// Longest docstring summary kept.
const DOC_CHARS: usize = 300;

static TEST_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)(tests?|testing)/|(^|/)test_[^/]*\.py$|_tests?\.py$|(^|/)conftest\.py$")
        .expect("valid regex")
});

thread_local! {
    static PARSER: RefCell<Option<Parser>> = const { RefCell::new(None) };
}

/// The Python language plugin.
#[derive(Debug, Default, Clone, Copy)]
pub struct PythonParser;

impl LanguageParser for PythonParser {
    fn id(&self) -> &'static str {
        "python"
    }

    fn accepts(&self, path: &str) -> bool {
        path.ends_with(".py")
    }

    fn parse(&self, path: &str, source: &[u8]) -> Result<ParsedFile> {
        let tree = PARSER.with(|cell| -> Result<Option<tree_sitter::Tree>> {
            let mut slot = cell.borrow_mut();
            if slot.is_none() {
                let mut p = Parser::new();
                p.set_language(&tree_sitter_python::LANGUAGE.into())
                    .map_err(|e| Error::Grammar {
                        language: "python",
                        message: e.to_string(),
                    })?;
                *slot = Some(p);
            }
            let p = slot.as_mut().expect("parser initialized above");
            // A parse can only fail on cancellation or a timeout, neither of which is set; treat
            // a None defensively as a file without units rather than an error.
            Ok(p.parse(source, None))
        })?;
        let mut out = ParsedFile {
            units: Vec::new(),
            vocab: Vec::new(),
            imports: Vec::new(),
            had_errors: false,
        };
        let mut vocab = Vocab::default();
        let mut path_bag = Vec::new();
        vocab.add(&path.replace('/', " "), 1, &mut path_bag);
        let Some(tree) = tree else {
            out.units
                .push(module_unit(path, source, None, &mut vocab, &path_bag));
            out.vocab = vocab.into_terms();
            out.had_errors = true;
            return Ok(out);
        };
        let root = tree.root_node();
        out.had_errors = root.has_error();
        out.units
            .push(module_unit(path, source, Some(root), &mut vocab, &path_bag));
        let mut ctx = Ctx {
            src: source,
            src_text: std::str::from_utf8(source).ok(),
            imports: &mut out.imports,
            path_bag: &path_bag,
            vocab: &mut vocab,
            units: &mut out.units,
        };
        ctx.collect_defs(root, 0, "", false);
        out.vocab = vocab.into_terms();
        Ok(out)
    }

    fn resolve_import(
        &self,
        from_path: &str,
        import: &Import,
        exists: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let mod_path = import.module.replace('.', "/");
        let mut bases: Vec<String> = Vec::new();
        if import.level > 0 {
            let mut dir = parent_dir(from_path);
            for _ in 1..import.level {
                dir = parent_dir(&dir);
            }
            bases.push(dir);
        } else {
            // Absolute imports: the repository root, then the common source roots.
            bases.extend(["".to_string(), "src".to_string(), "lib".to_string()]);
        }
        let mut out: Vec<String> = Vec::new();
        let push = |out: &mut Vec<String>, p: String| {
            if exists(&p) && !out.contains(&p) {
                out.push(p);
            }
        };
        for base in &bases {
            let join = |rest: &str| -> String {
                match (base.is_empty(), rest.is_empty()) {
                    (true, _) => rest.to_string(),
                    (false, true) => base.clone(),
                    (false, false) => format!("{base}/{rest}"),
                }
            };
            let m = join(&mod_path);
            if !mod_path.is_empty() {
                push(&mut out, format!("{m}.py"));
                push(&mut out, format!("{m}/__init__.py"));
            }
            for name in &import.names {
                if name == "*" {
                    continue;
                }
                let sub = if m.is_empty() {
                    name.clone()
                } else {
                    format!("{m}/{name}")
                };
                push(&mut out, format!("{sub}.py"));
                push(&mut out, format!("{sub}/__init__.py"));
            }
            if mod_path.is_empty() && import.level > 0 && import.names.is_empty() {
                push(&mut out, join("__init__.py"));
            }
            if !out.is_empty() {
                break;
            }
        }
        out
    }

    fn is_test_path(&self, path: &str) -> bool {
        TEST_PATH.is_match(path)
    }
}

/// Statement kinds whose children can be definitions or imports.
const STATEMENT_CONTAINERS: &[&str] = &[
    "block",
    "if_statement",
    "elif_clause",
    "else_clause",
    "try_statement",
    "except_clause",
    "except_group_clause",
    "finally_clause",
    "with_statement",
    "for_statement",
    "while_statement",
    "match_statement",
    "case_clause",
];

struct Ctx<'a> {
    src: &'a [u8],
    /// The whole file as text when it is valid UTF-8 (validated once), for cheap slicing.
    src_text: Option<&'a str>,
    imports: &'a mut Vec<Import>,
    path_bag: &'a [u32],
    vocab: &'a mut Vocab,
    units: &'a mut Vec<ParsedUnit>,
}

impl Ctx<'_> {
    /// Find definitions under `node`. `parent` is the enclosing unit's index; `in_class` says
    /// whether that unit is a class (so direct function definitions are methods).
    fn collect_defs(&mut self, node: Node, parent: u32, prefix: &str, in_class: bool) {
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        for child in children {
            let (outer, def) = match child.kind() {
                "decorated_definition" => match child.child_by_field_name("definition") {
                    Some(d) => (child, d),
                    None => continue,
                },
                "function_definition" | "class_definition" => (child, child),
                "import_statement" | "import_from_statement" => {
                    imports_of(child, self.src, self.imports);
                    continue;
                }
                // Definitions and imports are statements: descend only through statements that
                // contain other statements, never into expressions.
                k if STATEMENT_CONTAINERS.contains(&k) => {
                    self.collect_defs(child, parent, prefix, in_class);
                    continue;
                }
                _ => continue,
            };
            let Some(name_node) = def.child_by_field_name("name") else {
                continue;
            };
            let name = text(name_node, self.src);
            if name.is_empty() {
                continue;
            }
            let qualname = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}.{name}")
            };
            let is_class = def.kind() == "class_definition";
            let kind = if is_class {
                UnitKind::Class
            } else if in_class {
                UnitKind::Method
            } else {
                UnitKind::Function
            };
            let body = def.child_by_field_name("body");
            let full_doc = body.map(|b| docstring(b, self.src)).unwrap_or_default();
            let signature = if is_class {
                class_signature(def, self.src)
            } else {
                function_signature(def, self.src)
            };
            let mut bag = self.path_bag.to_vec();
            self.vocab.add(&qualname, 3, &mut bag);
            self.vocab.add(&full_doc, 1, &mut bag);
            self.vocab.add(
                &source_prefix(self.src, self.src_text, def, BODY_TERM_BYTES),
                1,
                &mut bag,
            );
            let terms = counts(bag);
            // Calls outside nested definitions; those of nested definitions are merged in below,
            // once the children are known, so each call node is visited once.
            let mut calls = calls_in(outer, self.src);
            calls.sort();
            calls.dedup();
            let bases = if is_class {
                bases_of(def, self.src)
            } else {
                Vec::new()
            };
            let idx = self.units.len() as u32;
            self.units.push(ParsedUnit {
                kind,
                qualname: qualname.clone(),
                parent: Some(parent),
                span: span(outer),
                signature,
                doc: summary(&full_doc),
                terms,
                calls,
                bases,
            });
            if let Some(b) = body {
                let first_child = self.units.len();
                self.collect_defs(b, idx, &qualname, is_class);
                let nested: Vec<String> = self.units[first_child..]
                    .iter()
                    .filter(|u| u.parent == Some(idx))
                    .flat_map(|u| u.calls.iter().cloned())
                    .collect();
                if !nested.is_empty() {
                    let me = &mut self.units[idx as usize];
                    me.calls.extend(nested);
                    me.calls.sort();
                    me.calls.dedup();
                }
            }
        }
    }
}

fn module_unit(
    path: &str,
    src: &[u8],
    root: Option<Node>,
    vocab: &mut Vocab,
    path_bag: &[u32],
) -> ParsedUnit {
    let full_doc = root.map(|r| docstring(r, src)).unwrap_or_default();
    let mut bag = Vec::with_capacity(path_bag.len() * 3);
    for _ in 0..3 {
        bag.extend_from_slice(path_bag);
    }
    vocab.add(&full_doc, 1, &mut bag);
    let terms = counts(bag);
    let lines = (src.iter().filter(|&&b| b == b'\n').count() as u32 + 1).max(1);
    ParsedUnit {
        kind: UnitKind::Module,
        qualname: MODULE_NAME.to_string(),
        parent: None,
        span: Span {
            start_line: 1,
            end_line: lines,
            start_byte: 0,
            end_byte: src.len() as u32,
        },
        signature: path.to_string(),
        doc: summary(&full_doc),
        terms,
        calls: Vec::new(),
        bases: Vec::new(),
    }
}

fn text<'a>(n: Node, src: &'a [u8]) -> &'a str {
    std::str::from_utf8(&src[n.byte_range()]).unwrap_or("")
}

/// Up to `max` bytes of a node's source, cut at a character boundary. Uses the file's
/// pre-validated text when there is one, so long bodies are not re-validated per definition.
fn source_prefix<'a>(
    src: &'a [u8],
    src_text: Option<&'a str>,
    n: Node,
    max: usize,
) -> std::borrow::Cow<'a, str> {
    let r = n.byte_range();
    let mut end = r.start + (r.end - r.start).min(max);
    match src_text {
        Some(s) => {
            while end > r.start && !s.is_char_boundary(end) {
                end -= 1;
            }
            std::borrow::Cow::Borrowed(&s[r.start..end])
        }
        None => String::from_utf8_lossy(&src[r.start..end]),
    }
}

fn span(n: Node) -> Span {
    Span {
        start_line: n.start_position().row as u32 + 1,
        end_line: n.end_position().row as u32 + 1,
        start_byte: n.start_byte() as u32,
        end_byte: n.end_byte() as u32,
    }
}

fn collapse(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars + 4));
    let mut n = 0;
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            n += 1;
            space = false;
        }
        if n >= max_chars {
            out.push('…');
            return out;
        }
        out.push(c);
        n += 1;
    }
    out
}

/// The docstring of a module or block: the first statement, if it is a string literal.
fn docstring(block: Node, src: &[u8]) -> String {
    let mut cursor = block.walk();
    let Some(first) = block
        .named_children(&mut cursor)
        .find(|n| n.kind() != "comment")
    else {
        return String::new();
    };
    if first.kind() != "expression_statement" {
        return String::new();
    }
    let Some(s) = first.named_child(0) else {
        return String::new();
    };
    if s.kind() != "string" && s.kind() != "concatenated_string" {
        return String::new();
    }
    string_value(s, src)
}

fn string_value(s: Node, src: &[u8]) -> String {
    let mut out = String::new();
    let mut stack = vec![s];
    while let Some(n) = stack.pop() {
        if n.kind() == "string_content" {
            out.push_str(text(n, src));
            continue;
        }
        let mut cursor = n.walk();
        let kids: Vec<Node> = n.named_children(&mut cursor).collect();
        for k in kids.into_iter().rev() {
            stack.push(k);
        }
    }
    out
}

/// First paragraph of a docstring, whitespace collapsed.
fn summary(doc: &str) -> String {
    let para = doc.trim().split("\n\n").next().unwrap_or("");
    collapse(para, DOC_CHARS)
}

fn function_signature(def: Node, src: &[u8]) -> String {
    let name = def
        .child_by_field_name("name")
        .map(|n| text(n, src))
        .unwrap_or("");
    let params = def
        .child_by_field_name("parameters")
        .map(|n| text(n, src))
        .unwrap_or("()");
    let ret = def
        .child_by_field_name("return_type")
        .map(|n| format!(" -> {}", text(n, src)))
        .unwrap_or_default();
    let is_async = def.child(0).is_some_and(|c| c.kind() == "async");
    collapse(
        &format!(
            "{}def {name}{params}{ret}",
            if is_async { "async " } else { "" }
        ),
        SIGNATURE_CHARS,
    )
}

fn class_signature(def: Node, src: &[u8]) -> String {
    let name = def
        .child_by_field_name("name")
        .map(|n| text(n, src))
        .unwrap_or("");
    let sup = def
        .child_by_field_name("superclasses")
        .map(|n| text(n, src))
        .unwrap_or("");
    collapse(&format!("class {name}{sup}"), SIGNATURE_CHARS)
}

/// Last name segment of an expression used as a callee or base: `x` for `x`, `c` for `a.b.c`,
/// `Base` for `Base[int]`.
fn last_name<'a>(n: Node, src: &'a [u8]) -> Option<&'a str> {
    match n.kind() {
        "identifier" => Some(text(n, src)),
        "attribute" => n.child_by_field_name("attribute").map(|a| text(a, src)),
        "subscript" => n
            .child_by_field_name("value")
            .and_then(|v| last_name(v, src)),
        _ => None,
    }
}

/// Callee names in `root` (a definition, with its decorators), not descending into nested
/// definitions: their calls are added to their parents after they are parsed. One cursor walks
/// the subtree in pre-order.
fn calls_in(root: Node, src: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cursor = root.walk();
    loop {
        let n = cursor.node();
        let nested = n.id() != root.id()
            && matches!(
                n.kind(),
                "function_definition" | "class_definition" | "decorated_definition"
            )
            && !is_definition_of(root, n);
        if !nested && n.kind() == "call" {
            if let Some(name) = n
                .child_by_field_name("function")
                .and_then(|f| last_name(f, src))
            {
                if !name.is_empty() {
                    out.push(name.to_string());
                }
            }
        }
        if !nested && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

/// True when `n` is the definition wrapped by the decorated definition `root`.
fn is_definition_of(root: Node, n: Node) -> bool {
    root.kind() == "decorated_definition"
        && root
            .child_by_field_name("definition")
            .is_some_and(|d| d.id() == n.id())
}

fn bases_of(def: Node, src: &[u8]) -> Vec<String> {
    let Some(sup) = def.child_by_field_name("superclasses") else {
        return Vec::new();
    };
    let mut cursor = sup.walk();
    let kids: Vec<Node> = sup.named_children(&mut cursor).collect();
    // Keyword arguments (metaclass=...) are not bases.
    kids.into_iter()
        .filter(|k| k.kind() != "keyword_argument")
        .filter_map(|k| last_name(k, src))
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The imports of one `import` or `from ... import` statement.
fn imports_of(n: Node, src: &[u8], out: &mut Vec<Import>) {
    let line = n.start_position().row as u32 + 1;
    let name_of = |name: Node| -> String {
        match name.kind() {
            "aliased_import" => name
                .child_by_field_name("name")
                .map(|x| text(x, src))
                .unwrap_or(""),
            _ => text(name, src),
        }
        .to_string()
    };
    let mut cursor = n.walk();
    if n.kind() == "import_statement" {
        for name in n.children_by_field_name("name", &mut cursor) {
            let module = name_of(name);
            if !module.is_empty() {
                out.push(Import {
                    module,
                    level: 0,
                    names: Vec::new(),
                    line,
                });
            }
        }
        return;
    }
    let (module, level) = match n.child_by_field_name("module_name") {
        Some(m) if m.kind() == "relative_import" => {
            let mut level = 0u32;
            let mut module = "";
            let mut c = m.walk();
            for part in m.children(&mut c) {
                match part.kind() {
                    "import_prefix" => {
                        level = text(part, src).bytes().filter(|&b| b == b'.').count() as u32
                    }
                    "dotted_name" => module = text(part, src),
                    _ => {}
                }
            }
            (module.to_string(), level)
        }
        Some(m) => (text(m, src).to_string(), 0),
        None => (String::new(), 0),
    };
    let mut names: Vec<String> = n
        .children_by_field_name("name", &mut cursor)
        .map(name_of)
        .filter(|s| !s.is_empty())
        .collect();
    let mut c2 = n.walk();
    if n.named_children(&mut c2)
        .any(|c| c.kind() == "wildcard_import")
    {
        names.push("*".to_string());
    }
    out.push(Import {
        module,
        level,
        names,
        line,
    });
}

fn parent_dir(p: &str) -> String {
    match p.rfind('/') {
        Some(i) => p[..i].to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> ParsedFile {
        PythonParser.parse("pkg/mod.py", src.as_bytes()).unwrap()
    }

    const SAMPLE: &str = r#""""Module doc.

More text."""
import os, sys as system
from . import sibling
from ..base import Model, helper as h
from .sub.deep import *

class QuerySet(BaseQuerySet, metaclass=Meta):
    """Lazy collection.

    Details."""

    def update(self, **kwargs) -> int:
        "Update rows."
        rows = self._fetch(kwargs)
        return helpers.count(rows)

    @property
    def db(self):
        def inner(x):
            return x
        return inner(1)

if TYPE_CHECKING:
    def typed_only(a: int, *args, b=2):
        pass

async def fetch(url):
    await client.get(url)
"#;

    #[test]
    fn units_in_source_order_with_kinds_and_qualnames() {
        let f = parse(SAMPLE);
        assert!(!f.had_errors);
        let names: Vec<(&str, UnitKind, Option<u32>)> = f
            .units
            .iter()
            .map(|u| (u.qualname.as_str(), u.kind, u.parent))
            .collect();
        assert_eq!(
            names,
            vec![
                ("<module>", UnitKind::Module, None),
                ("QuerySet", UnitKind::Class, Some(0)),
                ("QuerySet.update", UnitKind::Method, Some(1)),
                ("QuerySet.db", UnitKind::Method, Some(1)),
                ("QuerySet.db.inner", UnitKind::Function, Some(3)),
                ("typed_only", UnitKind::Function, Some(0)),
                ("fetch", UnitKind::Function, Some(0)),
            ]
        );
    }

    #[test]
    fn signatures_docs_calls_and_bases() {
        let f = parse(SAMPLE);
        let u = |q: &str| f.units.iter().find(|u| u.qualname == q).unwrap();
        assert_eq!(u("<module>").doc, "Module doc.");
        assert_eq!(u("<module>").signature, "pkg/mod.py");
        assert_eq!(
            u("QuerySet").signature,
            "class QuerySet(BaseQuerySet, metaclass=Meta)"
        );
        assert_eq!(u("QuerySet").doc, "Lazy collection.");
        assert_eq!(u("QuerySet").bases, vec!["BaseQuerySet"]);
        assert_eq!(
            u("QuerySet.update").signature,
            "def update(self, **kwargs) -> int"
        );
        assert_eq!(u("QuerySet.update").doc, "Update rows.");
        assert_eq!(u("QuerySet.update").calls, vec!["_fetch", "count"]);
        assert_eq!(
            u("typed_only").signature,
            "def typed_only(a: int, *args, b=2)"
        );
        assert_eq!(u("fetch").signature, "async def fetch(url)");
        assert_eq!(u("fetch").calls, vec!["get"]);
        // The decorated method's span starts at its decorator.
        let db = u("QuerySet.db");
        assert_eq!(
            &SAMPLE[db.span.start_byte as usize..db.span.start_byte as usize + 9],
            "@property"
        );
        // Qualname words weigh three times.
        let update = u("QuerySet.update");
        let id = f.vocab.iter().position(|t| t == "update").unwrap() as u32;
        assert!(update.terms.iter().any(|&(t, n)| t == id && n >= 3));
    }

    #[test]
    fn imports_with_levels_names_and_wildcards() {
        let f = parse(SAMPLE);
        let got: Vec<(String, u32, Vec<String>)> = f
            .imports
            .iter()
            .map(|i| (i.module.clone(), i.level, i.names.clone()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("os".into(), 0, vec![]),
                ("sys".into(), 0, vec![]),
                ("".into(), 1, vec!["sibling".into()]),
                ("base".into(), 2, vec!["Model".into(), "helper".into()]),
                ("sub.deep".into(), 1, vec!["*".into()]),
            ]
        );
    }

    #[test]
    fn resolves_relative_and_absolute_imports() {
        let files = [
            "pkg/__init__.py",
            "pkg/sibling.py",
            "base.py",
            "pkg/sub/deep.py",
            "src/lib/core.py",
            "lib2/__init__.py",
        ];
        let exists = |p: &str| files.contains(&p);
        let r = |m: &str, level: u32, names: &[&str]| {
            PythonParser.resolve_import(
                "pkg/mod.py",
                &Import {
                    module: m.into(),
                    level,
                    names: names.iter().map(|s| s.to_string()).collect(),
                    line: 1,
                },
                &exists,
            )
        };
        assert_eq!(r("", 1, &["sibling"]), vec!["pkg/sibling.py"]);
        assert_eq!(r("base", 2, &["Model"]), vec!["base.py"]);
        assert_eq!(r("sub.deep", 1, &["*"]), vec!["pkg/sub/deep.py"]);
        assert_eq!(r("lib.core", 0, &[]), vec!["src/lib/core.py"]);
        assert_eq!(r("lib2", 0, &[]), vec!["lib2/__init__.py"]);
        assert!(r("os", 0, &[]).is_empty());
    }

    #[test]
    fn broken_syntax_still_yields_units() {
        let f =
            parse("def ok(a):\n    return a\n\ndef broken(:\n    pass\n\nclass Fine:\n    pass\n");
        assert!(f.had_errors);
        assert!(f.units.iter().any(|u| u.qualname == "ok"));
        assert!(f.units.iter().any(|u| u.qualname == "Fine"));
    }

    #[test]
    fn non_utf8_and_empty_files_do_not_fail() {
        let f = PythonParser
            .parse("x.py", b"def f():\n    s = '\xff\xfe'\n")
            .unwrap();
        assert!(f.units.iter().any(|u| u.qualname == "f"));
        let e = PythonParser.parse("empty.py", b"").unwrap();
        assert_eq!(e.units.len(), 1);
    }

    #[test]
    fn test_paths() {
        for p in [
            "tests/test_a.py",
            "pkg/tests/x.py",
            "test_b.py",
            "pkg/c_test.py",
            "conftest.py",
            "testing/u.py",
        ] {
            assert!(PythonParser.is_test_path(p), "{p}");
        }
        for p in ["pkg/a.py", "contest.py", "latest/x.py"] {
            assert!(!PythonParser.is_test_path(p), "{p}");
        }
    }
}
