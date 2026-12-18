//! A language-agnostic parser for the languages without a dedicated grammar yet: JavaScript,
//! TypeScript, Go, Rust, Java, Kotlin, C#, Scala, Swift, C, C++, Ruby and PHP.
//!
//! It works on lines with comments and string contents blanked out (a small scanner per comment
//! style), finds definitions with per-family patterns (functions, classes, methods, interfaces,
//! structs, traits, impl blocks), ends each at its matching brace (or `end` for Ruby), nests them by
//! containment, and extracts the names called in each body, base types, JavaScript/TypeScript
//! imports and the comment above each definition. It is deliberately conservative: a definition
//! it misses still leaves its text searchable in the enclosing unit, and nothing here fails on
//! unusual syntax. A tree-sitter grammar per language can replace it language by language.

use super::{counts, Import, LanguageParser, ParsedFile, ParsedUnit, Vocab};
use crate::error::Result;
use crate::model::{Span, UnitKind, MODULE_NAME};
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

const BODY_TERM_BYTES: usize = 6000;
const SIGNATURE_CHARS: usize = 240;
const DOC_CHARS: usize = 300;
/// Lines searched for the opening brace of a definition.
const BRACE_LOOKAHEAD: usize = 4;

/// The language parser.
pub struct GenericParser;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Family {
    /// JavaScript and TypeScript.
    Js,
    Go,
    Rust,
    /// Java, Kotlin, C#, Scala, Swift.
    Jvm,
    /// C and C++.
    C,
    Ruby,
    Php,
}

fn family(path: &str) -> Option<Family> {
    let ext = path.rsplit_once('.')?.1;
    Some(match ext {
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Family::Js,
        "go" => Family::Go,
        "rs" => Family::Rust,
        "java" | "kt" | "kts" | "cs" | "scala" | "swift" => Family::Jvm,
        "c" | "cc" | "cpp" | "cxx" | "h" | "hpp" | "hh" => Family::C,
        "rb" => Family::Ruby,
        "php" => Family::Php,
        _ => return None,
    })
}

static TEST_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|/)(tests?|__tests__|spec|specs|testing)/|\.(test|spec)\.[a-z]+$|_test\.(go|rs|rb|php)$|(^|/)test_[^/]*$|Tests?\.(java|kt|cs|scala|swift)$|_spec\.rb$").expect("valid regex")
});

/// (pattern, class-like, name group, base groups). Class-like kinds open containers.
struct Pattern {
    re: Regex,
    class_like: bool,
    name: usize,
    bases: &'static [usize],
}

fn pats(list: &[(&str, bool, usize, &'static [usize])]) -> Vec<Pattern> {
    list.iter()
        .map(|&(re, class_like, name, bases)| Pattern {
            re: Regex::new(re).expect("valid regex"),
            class_like,
            name,
            bases,
        })
        .collect()
}

static JS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    pats(&[
        (
            r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][\w$]*)(?:\s*<[^>]*>)?(?:\s+extends\s+([\w$.]+))?(?:\s+implements\s+([\w$.,\s]+))?",
            true,
            1,
            &[2, 3],
        ),
        (
            r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?interface\s+([A-Za-z_$][\w$]*)(?:\s*<[^>]*>)?(?:\s+extends\s+([\w$.,\s]+))?",
            true,
            1,
            &[2],
        ),
        (
            r"^\s*(?:export\s+)?(?:declare\s+)?(?:const\s+)?enum\s+([A-Za-z_$][\w$]*)",
            true,
            1,
            &[],
        ),
        (
            r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][\w$]*)",
            false,
            1,
            &[],
        ),
        (
            r"^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*(?::[^=]+)?=\s*(?:async\s+)?(?:function\b|\([^)]*\)\s*(?::[^=]+)?=>|[A-Za-z_$][\w$]*\s*=>)",
            false,
            1,
            &[],
        ),
        (
            r"^\s*(?:export\s+)?(?:declare\s+)?type\s+([A-Za-z_$][\w$]*)\s*(?:<[^>]*>)?\s*=",
            false,
            1,
            &[],
        ),
    ])
});
static JS_METHOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:(?:public|private|protected|static|readonly|abstract|override|async|get|set|declare)\s+)*\*?\s*(#?[A-Za-z_$][\w$]*)\s*(?:<[^>]*>)?\s*\([^;]*$").expect("valid regex")
});
static GO: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    pats(&[
        (r"^func\s+(?:\([^)]*\)\s*)?([A-Za-z_]\w*)", false, 1, &[]),
        (
            r"^type\s+([A-Za-z_]\w*)(?:\[[^\]]*\])?\s+(?:struct|interface)\b",
            true,
            1,
            &[],
        ),
    ])
});
static RUST: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    pats(&[
        (
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:default\s+)?(?:const\s+)?(?:async\s+)?(?:unsafe\s+)?(?:extern\s+\S+\s+)?fn\s+([A-Za-z_]\w*)",
            false,
            1,
            &[],
        ),
        (
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:struct|enum|union|trait)\s+([A-Za-z_]\w*)",
            true,
            1,
            &[],
        ),
        (
            r"^\s*(?:unsafe\s+)?impl\b(?:\s*<[^>]*>)?\s+(?:([\w:]+)(?:<[^>]*>)?\s+for\s+)?([\w:]+)",
            true,
            2,
            &[1],
        ),
        (
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*\{",
            true,
            1,
            &[],
        ),
    ])
});
static JVM: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    pats(&[
        (
            r"^\s*(?:@\w+(?:\([^)]*\))?\s+)*(?:(?:public|private|protected|internal|static|abstract|final|sealed|open|data|partial|inner|case|enum|annotation|value|fileprivate)\s+)*(?:class|interface|enum|struct|object|record|trait|protocol|extension)\s+([A-Za-z_]\w*)(?:\s*<[^>]*>)?(?:\s*\([^)]*\))?(?:\s*(?:extends|:)\s*([\w.<>]+))?",
            true,
            1,
            &[2],
        ),
        (
            r"^\s*(?:(?:public|private|protected|internal|static|override|open|suspend|inline|operator|infix|tailrec|final|abstract|fileprivate|mutating)\s+)*(?:fun|func|def)\s+(?:<[^>]*>\s*)?(?:[\w.]+\.)?([A-Za-z_]\w*)",
            false,
            1,
            &[],
        ),
    ])
});
static JVM_METHOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:@\w+(?:\([^)]*\))?\s+)*(?:(?:public|private|protected|internal|static|final|abstract|synchronized|native|virtual|override|async|sealed|extern|unsafe|new|default)\s+)*(?:<[^>]*>\s*)?[\w<>\[\],.?]+\s+([A-Za-z_]\w*)\s*\([^;]*$").expect("valid regex")
});
static C_FAMILY: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    pats(&[
        (
            r"^\s*(?:template\s*<[^>]*>\s*)?(?:class|struct|union|namespace)\s+([A-Za-z_]\w*)(?:\s*:\s*(?:public|private|protected)?\s*([\w:]+))?[^;]*$",
            true,
            1,
            &[2],
        ),
        (
            r"^(?:[\w:<>,*&~\s]+?[\s*&])?((?:[A-Za-z_]\w*::)*~?[A-Za-z_]\w*)\s*\([^;]*\)\s*(?:const\s*)?(?:noexcept\s*)?(?:override\s*)?\{?\s*$",
            false,
            1,
            &[],
        ),
    ])
});
static RUBY: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    pats(&[
        (
            r"^\s*(?:class|module)\s+([A-Z][\w:]*)(?:\s*<\s*([\w:]+))?",
            true,
            1,
            &[2],
        ),
        (r"^\s*def\s+(?:self\.)?([A-Za-z_]\w*[?!=]?)", false, 1, &[]),
    ])
});
static PHP: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
    pats(&[
        (
            r"^\s*(?:(?:abstract|final|readonly)\s+)*(?:class|interface|trait|enum)\s+([A-Za-z_]\w*)(?:\s+extends\s+([\w\\]+))?",
            true,
            1,
            &[2],
        ),
        (
            r"^\s*(?:(?:public|private|protected|static|abstract|final)\s+)*function\s+&?\s*([A-Za-z_]\w*)",
            false,
            1,
            &[],
        ),
    ])
});

static CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([A-Za-z_$][\w$]*)\s*(?:<[\w\s,<>]*>)?\s*\(").expect("valid regex")
});
static JS_IMPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|\s)(?:import|export)\b[^'"]*?\bfrom\s*['"]([^'"]+)['"]|^\s*import\s*['"]([^'"]+)['"]|\brequire\(\s*['"]([^'"]+)['"]\s*\)|\bimport\(\s*['"]([^'"]+)['"]\s*\)"#).expect("valid regex")
});
static IMPORT_NAMES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([^}]*)\}").expect("valid regex"));

const KEYWORDS: &[&str] = &[
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "return",
    "function",
    "fn",
    "func",
    "def",
    "new",
    "typeof",
    "sizeof",
    "await",
    "yield",
    "match",
    "elif",
    "else",
    "when",
    "do",
    "try",
    "throw",
    "super",
    "this",
    "self",
    "case",
    "and",
    "or",
    "not",
    "in",
    "of",
    "delete",
    "void",
    "using",
    "lock",
    "foreach",
    "unless",
    "until",
    "assert",
    "import",
    "require",
    "export",
    "constructor",
    "class",
    "struct",
    "impl",
    "where",
    "loop",
    "defer",
    "go",
    "select",
    "panic",
    "println",
    "print",
    "printf",
    "var",
    "let",
    "const",
    "static",
    "public",
    "private",
];

/// Lines of a file with comment text and string contents replaced by spaces (quotes kept), so
/// patterns and brace counting see only code. Returns (code lines, raw lines).
fn clean_lines(src: &str, fam: Family) -> Vec<String> {
    #[derive(PartialEq, Clone, Copy)]
    enum S {
        Code,
        Line,
        Block,
        Str(char),
    }
    let hash_comments = matches!(fam, Family::Ruby | Family::Php);
    let templates = fam == Family::Js;
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut st = S::Code;
    // Open `${…}` expressions inside template literals: the brace depth within each.
    let mut tpl: Vec<u32> = Vec::new();
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            if st == S::Line {
                st = S::Code;
            }
            // Strings other than template literals do not span lines; recover from a stray quote.
            if matches!(st, S::Str(q) if q != '`') {
                st = S::Code;
            }
            out.push(std::mem::take(&mut cur));
            continue;
        }
        match st {
            S::Code => {
                if c == '/' && chars.peek() == Some(&'/') {
                    st = S::Line;
                    cur.push(' ');
                } else if c == '/' && chars.peek() == Some(&'*') {
                    chars.next();
                    st = S::Block;
                    cur.push_str("  ");
                } else if c == '#' && hash_comments {
                    st = S::Line;
                    cur.push(' ');
                } else if c == '\'' && fam == Family::Rust {
                    // A char literal ('x', '\n', '\u{..}') or a lifetime ('a).
                    let mut look = chars.clone();
                    match (look.next(), look.next()) {
                        (Some('\\'), _) => {
                            cur.push(' ');
                            while let Some(&n) = chars.peek() {
                                if n == '\n' {
                                    break;
                                }
                                chars.next();
                                cur.push(' ');
                                if n == '\'' {
                                    break;
                                }
                            }
                        }
                        (Some(x), Some('\'')) if x != '\n' => {
                            chars.next();
                            chars.next();
                            cur.push_str("   ");
                        }
                        _ => cur.push(c),
                    }
                } else if c == '"' || c == '`' || c == '\'' {
                    st = S::Str(c);
                    cur.push(c);
                } else if templates && !tpl.is_empty() && c == '{' {
                    *tpl.last_mut().expect("non-empty") += 1;
                    cur.push(c);
                } else if templates && !tpl.is_empty() && c == '}' {
                    if tpl.last() == Some(&0) {
                        tpl.pop();
                        st = S::Str('`');
                        cur.push(' ');
                    } else {
                        *tpl.last_mut().expect("non-empty") -= 1;
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            }
            S::Line => cur.push(' '),
            S::Block => {
                if c == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    st = S::Code;
                    cur.push_str("  ");
                } else {
                    cur.push(' ');
                }
            }
            S::Str(q) => {
                if c == '\\' {
                    // An escaped character; an escaped newline still ends the line.
                    if chars.peek().is_some_and(|&n| n != '\n') {
                        chars.next();
                    }
                    cur.push_str("  ");
                } else if c == q {
                    st = S::Code;
                    cur.push(c);
                } else if q == '`' && templates && c == '$' && chars.peek() == Some(&'{') {
                    chars.next();
                    tpl.push(0);
                    st = S::Code;
                    cur.push_str("  ");
                } else {
                    cur.push(' ');
                }
            }
        }
    }
    out.push(cur);
    out
}

struct Def {
    name: String,
    class_like: bool,
    bases: Vec<String>,
    start: usize,
    end: usize,
}

fn indent(s: &str) -> usize {
    s.len() - s.trim_start().len()
}

/// The last line of a definition starting at `start`: the line where the brace opened at or after
/// `start` closes; for Ruby, the `end` at the same indentation; a definition without a body
/// (a declaration, a type alias, an arrow function without braces) ends at its `;` or its line.
fn end_of(lines: &[String], start: usize, fam: Family) -> usize {
    if fam == Family::Ruby {
        let ind = indent(&lines[start]);
        for (i, l) in lines.iter().enumerate().skip(start + 1) {
            let t = l.trim();
            if indent(l) == ind && (t == "end" || t.starts_with("end ") || t.starts_with("end.")) {
                return i;
            }
            if indent(l) < ind && !t.is_empty() {
                return i.saturating_sub(1).max(start);
            }
        }
        return lines.len() - 1;
    }
    let mut depth: i64 = 0;
    let mut opened = false;
    for (i, l) in lines.iter().enumerate().skip(start) {
        for c in l.chars() {
            match c {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => {
                    depth -= 1;
                    if opened && depth <= 0 {
                        return i;
                    }
                }
                ';' if !opened && depth == 0 => return i,
                _ => {}
            }
        }
        if !opened && i >= start + BRACE_LOOKAHEAD {
            return start;
        }
    }
    lines.len() - 1
}

fn find_defs(lines: &[String], fam: Family) -> Vec<Def> {
    let patterns: &[Pattern] = match fam {
        Family::Js => &JS,
        Family::Go => &GO,
        Family::Rust => &RUST,
        Family::Jvm => &JVM,
        Family::C => &C_FAMILY,
        Family::Ruby => &RUBY,
        Family::Php => &PHP,
    };
    let method = match fam {
        Family::Js => Some(&*JS_METHOD),
        Family::Jvm | Family::C => Some(&*JVM_METHOD),
        _ => None,
    };
    let mut defs: Vec<Def> = Vec::new();
    // Open class-like containers: (end line, index in defs).
    let mut open: Vec<(usize, usize)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        while open.last().is_some_and(|&(end, _)| end < i) {
            open.pop();
        }
        if line.trim().is_empty() {
            continue;
        }
        let mut found: Option<(String, bool, Vec<String>)> = None;
        for p in patterns {
            if let Some(c) = p.re.captures(line) {
                if let Some(n) = c.get(p.name) {
                    let bases: Vec<String> = p
                        .bases
                        .iter()
                        .filter_map(|&b| c.get(b))
                        .flat_map(|m| {
                            m.as_str()
                                .split([',', ' '])
                                .map(|s| {
                                    s.trim()
                                        .rsplit(['.', ':', '\\'])
                                        .next()
                                        .unwrap_or("")
                                        .to_string()
                                })
                                .filter(|s| !s.is_empty() && s != "implements" && s != "extends")
                                .collect::<Vec<_>>()
                        })
                        .collect();
                    found = Some((
                        n.as_str()
                            .rsplit("::")
                            .next()
                            .unwrap_or(n.as_str())
                            .to_string(),
                        p.class_like,
                        bases,
                    ));
                    break;
                }
            }
        }
        // Methods: only directly inside a class-like body.
        if found.is_none() {
            if let (Some(re), Some(&(_, ci))) = (method, open.last()) {
                let body_indent = indent(&lines[defs[ci].start]);
                if indent(line) > body_indent {
                    if let Some(c) = re.captures(line) {
                        let name = c[1].trim_start_matches('#').to_string();
                        if !KEYWORDS.contains(&name.as_str()) {
                            found = Some((name, false, Vec::new()));
                        }
                    }
                }
            }
        }
        let Some((name, class_like, bases)) = found else {
            continue;
        };
        if KEYWORDS.contains(&name.as_str()) {
            continue;
        }
        let end = end_of(lines, i, fam).max(i);
        defs.push(Def {
            name,
            class_like,
            bases,
            start: i,
            end,
        });
        if class_like {
            open.push((end, defs.len() - 1));
        }
    }
    defs
}

/// The comment block directly above `line` (raw text), as a one-paragraph summary.
fn doc_above(raw: &[&str], line: usize) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut i = line;
    while i > 0 {
        let t = raw[i - 1].trim();
        let is_comment = t.starts_with("//")
            || t.starts_with('*')
            || t.starts_with("/*")
            || t.starts_with('#')
            || t.starts_with("///");
        if !is_comment || t.starts_with("#[") || t.starts_with("#!") || t.starts_with("#include") {
            break;
        }
        parts.push(t);
        i -= 1;
    }
    parts.reverse();
    let text: Vec<String> = parts
        .iter()
        .map(|t| {
            t.trim_start_matches(['/', '*', '#', '!'])
                .trim_end_matches("*/")
                .trim()
                .to_string()
        })
        .filter(|t| !t.starts_with('@'))
        .collect();
    let joined = text.join(" ");
    let first = joined.split("  ").next().unwrap_or("").trim();
    collapse(first, DOC_CHARS)
}

fn collapse(s: &str, max: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max {
        joined
    } else {
        let mut t: String = joined.chars().take(max).collect();
        t.push('…');
        t
    }
}

fn signature(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('{').trim_end();
    collapse(t, SIGNATURE_CHARS)
}

fn line_starts(src: &str) -> Vec<usize> {
    let mut v = vec![0];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            v.push(i + 1);
        }
    }
    v
}

fn prefix(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl LanguageParser for GenericParser {
    fn id(&self) -> &'static str {
        "generic"
    }

    fn accepts(&self, path: &str) -> bool {
        family(path).is_some() && !path.ends_with(".d.ts") && !path.contains(".min.")
    }

    fn parse(&self, path: &str, source: &[u8]) -> Result<ParsedFile> {
        let fam = family(path).unwrap_or(Family::C);
        let text = String::from_utf8_lossy(source);
        let raw: Vec<&str> = text.split('\n').collect();
        let lines = clean_lines(&text, fam);
        let starts = line_starts(&text);
        let byte_at = |line: usize| -> u32 { *starts.get(line).unwrap_or(&text.len()) as u32 };
        let line_end_byte = |line: usize| -> u32 {
            starts
                .get(line + 1)
                .map_or(text.len(), |&b| b.saturating_sub(1)) as u32
        };

        let mut vocab = Vocab::default();
        let mut path_bag = Vec::new();
        vocab.add(&path.replace('/', " "), 1, &mut path_bag);
        let defs = find_defs(&lines, fam);

        // Owner of each line: the innermost definition covering it (0 = module).
        let n_lines = lines.len();
        let mut owner = vec![0u32; n_lines];
        let mut units: Vec<ParsedUnit> = Vec::with_capacity(defs.len() + 1);
        let mut module_bag = Vec::new();
        for _ in 0..3 {
            module_bag.extend_from_slice(&path_bag);
        }
        let module_doc = doc_above(
            &raw,
            raw.iter()
                .position(|l| !l.trim().is_empty() && !l.trim_start().starts_with(['/', '*', '#']))
                .unwrap_or(0),
        );
        vocab.add(&module_doc, 1, &mut module_bag);
        units.push(ParsedUnit {
            kind: UnitKind::Module,
            qualname: MODULE_NAME.to_string(),
            parent: None,
            span: Span {
                start_line: 1,
                end_line: n_lines.max(1) as u32,
                start_byte: 0,
                end_byte: text.len() as u32,
            },
            signature: path.to_string(),
            doc: module_doc,
            terms: Vec::new(),
            calls: Vec::new(),
            bases: Vec::new(),
        });
        let mut stack: Vec<(usize, u32)> = Vec::new(); // (end line, unit index)
        for d in &defs {
            while stack.last().is_some_and(|&(end, _)| end < d.start) {
                stack.pop();
            }
            let parent = stack.last().map_or(0, |&(_, u)| u);
            let parent_unit = &units[parent as usize];
            let qualname = if parent == 0 {
                d.name.clone()
            } else {
                format!("{}.{}", parent_unit.qualname, d.name)
            };
            let kind = if d.class_like {
                UnitKind::Class
            } else if parent != 0 && parent_unit.kind == UnitKind::Class {
                UnitKind::Method
            } else {
                UnitKind::Function
            };
            let idx = units.len() as u32;
            let end = d.end.min(n_lines - 1);
            for o in owner.iter_mut().take(end + 1).skip(d.start) {
                *o = idx;
            }
            let body = &text[byte_at(d.start) as usize..line_end_byte(end) as usize];
            let mut bag = path_bag.clone();
            for _ in 0..3 {
                vocab.add(&qualname, 1, &mut bag);
            }
            let doc = doc_above(&raw, d.start);
            vocab.add(&doc, 1, &mut bag);
            vocab.add(prefix(body, BODY_TERM_BYTES), 1, &mut bag);
            units.push(ParsedUnit {
                kind,
                qualname,
                parent: Some(parent),
                span: Span {
                    start_line: d.start as u32 + 1,
                    end_line: end as u32 + 1,
                    start_byte: byte_at(d.start),
                    end_byte: line_end_byte(end),
                },
                signature: signature(raw.get(d.start).copied().unwrap_or("")),
                doc,
                terms: counts(bag),
                calls: Vec::new(),
                bases: d.bases.clone(),
            });
            stack.push((end, idx));
        }
        units[0].terms = counts(module_bag);

        // Calls, per owning unit; a definition's own name on its first line is not a call.
        let mut calls: Vec<BTreeSet<String>> = vec![BTreeSet::new(); units.len()];
        for (i, l) in lines.iter().enumerate() {
            let o = owner[i] as usize;
            for c in CALL.captures_iter(l) {
                let name = &c[1];
                if KEYWORDS.contains(&name)
                    || (o != 0
                        && units[o].span.start_line as usize == i + 1
                        && units[o].qualname.ends_with(name))
                {
                    continue;
                }
                calls[o].insert(name.to_string());
            }
        }
        for (u, c) in units.iter_mut().zip(calls) {
            u.calls = c.into_iter().collect();
        }

        let mut imports = Vec::new();
        if fam == Family::Js {
            for (i, l) in raw.iter().enumerate() {
                for c in JS_IMPORT.captures_iter(l) {
                    let Some(m) = (1..=4).find_map(|g| c.get(g)) else {
                        continue;
                    };
                    let names = IMPORT_NAMES
                        .captures(l)
                        .map(|n| {
                            n[1].split(',')
                                .filter_map(|x| x.split(" as ").next())
                                .map(|x| x.trim().trim_start_matches("type ").to_string())
                                .filter(|x| !x.is_empty())
                                .collect()
                        })
                        .unwrap_or_default();
                    imports.push(Import {
                        module: m.as_str().to_string(),
                        level: 0,
                        names,
                        line: i as u32 + 1,
                    });
                }
            }
        }
        Ok(ParsedFile {
            units,
            vocab: vocab.into_terms(),
            imports,
            had_errors: false,
        })
    }

    fn resolve_import(
        &self,
        from_path: &str,
        import: &Import,
        exists: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let m = import.module.as_str();
        if !(m.starts_with("./") || m.starts_with("../")) {
            return Vec::new();
        }
        let mut dir: Vec<&str> = from_path.split('/').collect();
        dir.pop();
        for part in m.split('/') {
            match part {
                "." | "" => {}
                ".." => {
                    dir.pop();
                }
                p => dir.push(p),
            }
        }
        let base = dir.join("/");
        let stem = ["js", "mjs", "cjs", "jsx"]
            .iter()
            .find_map(|e| base.strip_suffix(&format!(".{e}")))
            .unwrap_or(&base)
            .to_string();
        let mut candidates = vec![base.clone()];
        for s in [&stem, &base] {
            for e in ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"] {
                candidates.push(format!("{s}.{e}"));
            }
            for e in ["ts", "tsx", "js", "jsx"] {
                candidates.push(format!("{s}/index.{e}"));
            }
        }
        let mut seen = BTreeSet::new();
        candidates
            .into_iter()
            .filter(|c| exists(c) && seen.insert(c.clone()))
            .take(1)
            .collect()
    }

    fn is_test_path(&self, path: &str) -> bool {
        TEST_PATH.is_match(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(path: &str, src: &str) -> Vec<(String, UnitKind, u32, u32)> {
        GenericParser
            .parse(path, src.as_bytes())
            .unwrap()
            .units
            .into_iter()
            .map(|u| (u.qualname, u.kind, u.span.start_line, u.span.end_line))
            .collect()
    }

    #[test]
    fn typescript_classes_methods_functions_and_arrows() {
        let src = r#"import { add, sub as minus } from "./math.js";
// Totals for an order.
export class Order extends Base implements Priced {
  private lines: Line[] = [];
  /** Sum of the lines. */
  total(discount = 0): number {
    if (discount > 0) { return add(this.sum(), -discount); }
    return this.sum();
  }
  static from(x: string) {
    return new Order();
  }
}

export async function checkout(order: Order) {
  const s = "{ not a brace";
  return order.total(lookup(code));
}

export const lookup = (code: string) => code === "TEN" ? 10 : 0;
type Id = string;
"#;
        let u = units("src/order.ts", src);
        let names: Vec<&str> = u.iter().map(|x| x.0.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "<module>",
                "Order",
                "Order.total",
                "Order.from",
                "checkout",
                "lookup",
                "Id"
            ]
        );
        assert_eq!(u[1].1, UnitKind::Class);
        assert_eq!((u[1].2, u[1].3), (3, 13));
        assert_eq!(u[2].1, UnitKind::Method);
        assert_eq!((u[2].2, u[2].3), (6, 9));
        assert_eq!(
            (u[4].2, u[4].3),
            (15, 18),
            "a brace inside a string does not count"
        );
        let p = GenericParser.parse("src/order.ts", src.as_bytes()).unwrap();
        assert_eq!(p.units[1].bases, vec!["Base", "Priced"]);
        assert_eq!(p.units[2].doc, "Sum of the lines.");
        assert!(
            p.units[2].calls.contains(&"add".to_string())
                && p.units[2].calls.contains(&"sum".to_string())
        );
        assert!(!p.units[2].calls.contains(&"if".to_string()));
        assert!(p.units[4].calls.contains(&"lookup".to_string()));
        assert_eq!(p.imports[0].module, "./math.js");
        assert_eq!(p.imports[0].names, vec!["add", "sub"]);
        assert_eq!(p.units[1].doc, "Totals for an order.");
    }

    #[test]
    fn go_rust_java_ruby() {
        let go = "package billing\n\ntype Order struct {\n\tLines []int\n}\n\nfunc (o *Order) Total() int {\n\treturn sum(o.Lines)\n}\n\nfunc sum(xs []int) int {\n\treturn 0\n}\n";
        let u = units("billing/order.go", go);
        assert_eq!(
            u.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec!["<module>", "Order", "Total", "sum"]
        );
        assert_eq!((u[2].2, u[2].3), (7, 9));

        let rs = "pub struct Order { lines: Vec<u32> }\n\nimpl Priced for Order {\n    fn total(&self) -> u32 {\n        self.lines.iter().sum()\n    }\n}\n\npub fn checkout(o: &Order) -> u32 { o.total() }\n";
        let u = units("src/order.rs", rs);
        assert_eq!(
            u.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec!["<module>", "Order", "Order", "Order.total", "checkout"]
        );
        assert_eq!(u[3].1, UnitKind::Method);

        let java = "package a;\n\npublic class Order extends Base {\n    public int total(int discount) {\n        return sum() - discount;\n    }\n\n    private static List<String> names() {\n        return null;\n    }\n}\n";
        let u = units("src/main/java/a/Order.java", java);
        assert_eq!(
            u.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec!["<module>", "Order", "Order.total", "Order.names"]
        );

        let rb = "class Order < Base\n  def total\n    lines.sum\n  end\n\n  def self.build\n    new\n  end\nend\n";
        let u = units("app/models/order.rb", rb);
        assert_eq!(
            u.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec!["<module>", "Order", "Order.total", "Order.build"]
        );
        assert_eq!((u[2].2, u[2].3), (2, 4));
        assert_eq!((u[1].2, u[1].3), (1, 9));
    }

    #[test]
    fn imports_resolve_relative_paths_and_tests_are_recognized() {
        let exists = |p: &str| ["src/math.ts", "src/util/index.ts"].contains(&p);
        let imp = |m: &str| Import {
            module: m.into(),
            level: 0,
            names: vec![],
            line: 1,
        };
        assert_eq!(
            GenericParser.resolve_import("src/order.ts", &imp("./math.js"), &exists),
            vec!["src/math.ts"]
        );
        assert_eq!(
            GenericParser.resolve_import("src/a/b.ts", &imp("../util"), &exists),
            vec!["src/util/index.ts"]
        );
        assert!(GenericParser
            .resolve_import("src/order.ts", &imp("react"), &exists)
            .is_empty());
        for t in [
            "src/order.test.ts",
            "__tests__/a.js",
            "pkg/order_test.go",
            "spec/order_spec.rb",
            "src/test/java/a/OrderTest.java",
        ] {
            assert!(GenericParser.is_test_path(t), "{t}");
        }
        assert!(!GenericParser.is_test_path("src/order.ts"));
        assert!(!GenericParser.accepts("types/index.d.ts"));
        assert!(GenericParser.accepts("lib/a.mjs"));
    }

    #[test]
    fn nested_template_literals_and_rust_char_literals_do_not_break_nesting() {
        let ts = "class S {\n  submit(): T {\n    const m = `Not ${p}${e ? `. Send the tool's fields, then ${n}` : \"\"}`;\n    return { run() { return m; } };\n  }\n\n  private make(): C {\n    return {};\n  }\n}\n";
        let u = units("src/s.ts", ts);
        assert_eq!(
            u.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(),
            vec!["<module>", "S", "S.submit", "S.make"]
        );
        assert_eq!((u[2].2, u[2].3), (2, 5));
        let rs = "fn scan(c: char) -> i32 {\n    match c {\n        '{' => 1,\n        '}' => -1,\n        '\\'' => 0,\n        _ => 0,\n    }\n}\n\nfn next<'a>(s: &'a str) -> &'a str {\n    s\n}\n";
        let u = units("src/scan.rs", rs);
        assert_eq!(
            u.iter()
                .map(|x| (x.0.as_str(), x.2, x.3))
                .collect::<Vec<_>>(),
            vec![("<module>", 1, 13), ("scan", 1, 8), ("next", 10, 12)]
        );
    }

    #[test]
    fn odd_input_never_fails() {
        for src in [
            "",
            "}}}}",
            "{{{{",
            "class",
            "function (",
            "\"unterminated\n'x",
            "/* open comment",
        ] {
            let p = GenericParser.parse("x.js", src.as_bytes()).unwrap();
            assert_eq!(p.units[0].qualname, "<module>");
        }
        let bytes = [0xff, 0xfe, b'f', b'n', b' ', b'a', b'(', b')', b'{', b'}'];
        assert!(GenericParser.parse("x.rs", &bytes).is_ok());
    }
}
