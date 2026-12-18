//! Tools, tool sets and environments, and the argument handling that makes weak models'
//! calls usable: repair of malformed JSON, coercion to the schema's types, and error
//! messages that say exactly what to change.

use crate::message::Part;
use crate::model::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: Vec<Part>,
    #[serde(default)]
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(text: impl Into<String>) -> ToolOutput {
        ToolOutput {
            content: vec![Part::text(text)],
            is_error: false,
        }
    }
    pub fn err(text: impl Into<String>) -> ToolOutput {
        ToolOutput {
            content: vec![Part::text(text)],
            is_error: true,
        }
    }
    pub fn text(&self) -> String {
        crate::message::parts_text(&self.content)
    }
}

/// A tool definition with what the kernel needs to manage its results.
#[derive(Debug, Clone)]
pub struct ToolDef {
    pub spec: ToolSpec,
    /// The tool changes nothing: its result can be dropped from context and fetched again.
    pub read_only: bool,
    /// Never stub this tool's results (short, load-bearing answers).
    pub keep: bool,
}

impl ToolDef {
    pub fn new(name: &str, description: &str, input_schema: Value) -> ToolDef {
        ToolDef {
            spec: ToolSpec {
                name: name.into(),
                description: description.into(),
                input_schema,
            },
            read_only: false,
            keep: false,
        }
    }
    pub fn read_only(mut self) -> ToolDef {
        self.read_only = true;
        self
    }
    pub fn keep(mut self) -> ToolDef {
        self.keep = true;
        self
    }
}

/// What a call did to a named resource (a file, a table). The context engine uses it to drop
/// results that a later call made obsolete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Touch {
    /// The result shows the whole current state of the resource.
    Read(String),
    /// The result shows part of the resource (`part` names which: a line range, a query).
    ReadPart { key: String, part: String },
    /// The call changed the resource: earlier reads of it are stale.
    Write(String),
}

/// A set of tools sharing state.
pub trait ToolSet {
    fn defs(&self) -> Vec<ToolDef>;
    fn call(&mut self, name: &str, input: &Value) -> ToolOutput;
    fn touch(&self, _name: &str, _input: &Value) -> Option<Touch> {
        None
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvStatus {
    /// Set when the world ended the episode (a game over, a closed ticket), with the reason.
    pub done: Option<String>,
    /// A progress signal, when the environment has one.
    pub score: Option<f64>,
}

/// The world an agent acts in. Its tools are the action space.
pub trait Environment: ToolSet {
    fn name(&self) -> String;
    /// What the agent sees at the start, besides the task (may be empty).
    fn observe(&mut self) -> String {
        String::new()
    }
    /// True when the world can end the episode by itself: the kernel then asks `status` after every step.
    fn episodic(&self) -> bool {
        false
    }
    fn status(&self) -> EnvStatus {
        EnvStatus::default()
    }
    /// Save the world's state and return a handle, when the environment can.
    fn snapshot(&mut self) -> Option<String> {
        None
    }
    fn restore(&mut self, _handle: &str) -> bool {
        false
    }
}

/// An environment with no tools: the model answers from the task alone.
pub struct NullEnvironment;
impl ToolSet for NullEnvironment {
    fn defs(&self) -> Vec<ToolDef> {
        Vec::new()
    }
    fn call(&mut self, name: &str, _input: &Value) -> ToolOutput {
        ToolOutput::err(format!("Unknown tool: {name}"))
    }
}
impl Environment for NullEnvironment {
    fn name(&self) -> String {
        "none".into()
    }
}

// ---------------------------------------------------------------------------------------------
// Argument repair and coercion

/// Repair tool arguments that are not valid JSON, when the intent is unambiguous: Markdown
/// fences or prose around one object, trailing commas, an object cut off before its closing
/// brackets, or the same object sent twice.
pub fn repair_json(raw: &str) -> Option<Value> {
    let mut text = raw.trim();
    if let Some(rest) = text.strip_prefix("```") {
        let rest = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        text = rest.trim_start();
        text = text.strip_suffix("```").unwrap_or(text).trim_end();
    }
    let start = text.find('{')?;
    let text = &text[start..];
    let bytes = text.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut objects: Vec<&str> = Vec::new();
    let mut in_string = false;
    let mut from = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            if ch == b'\\' {
                i += 1;
            } else if ch == b'"' {
                in_string = false;
            }
        } else if ch == b'"' {
            in_string = true;
        } else if ch == b'{' || ch == b'[' {
            if stack.is_empty() {
                from = i;
            }
            stack.push(if ch == b'{' { b'}' } else { b']' });
        } else if ch == b'}' || ch == b']' {
            if stack.pop() != Some(ch) {
                return None;
            }
            if stack.is_empty() {
                objects.push(&text[from..=i]);
            }
        }
        i += 1;
    }
    let parse = |t: &str| {
        serde_json::from_str::<Value>(&fix_commas(t))
            .ok()
            .filter(|v| v.is_object())
    };
    if !stack.is_empty() && objects.is_empty() {
        // Cut off mid-object: close an open string, drop a dangling comma or key, close the brackets.
        let mut t = text[from..].to_string();
        if in_string {
            t.push('"');
        }
        let trimmed = t.trim_end().trim_end_matches(',').to_string();
        let mut candidates = vec![trimmed.clone()];
        if let Some(pos) = trimmed.rfind(',') {
            candidates.push(trimmed[..pos].to_string());
        }
        let closing: String = stack.iter().rev().map(|&c| c as char).collect();
        for c in candidates {
            if let Some(v) = parse(&format!("{c}{closing}")) {
                return Some(v);
            }
        }
        return None;
    }
    if !stack.is_empty() || objects.is_empty() {
        return None;
    }
    let parsed: Vec<Value> = objects.iter().filter_map(|o| parse(o)).collect();
    if parsed.len() != objects.len() {
        return None;
    }
    if parsed.iter().all(|v| v == &parsed[0]) {
        Some(parsed[0].clone())
    } else {
        None
    }
}

fn fix_commas(t: &str) -> String {
    // Remove a comma directly before a closing bracket, outside strings.
    let mut out = String::with_capacity(t.len());
    let chars: Vec<char> = t.chars().collect();
    let mut in_string = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && (chars[j] == '}' || chars[j] == ']') {
                // skip the comma
            } else {
                out.push(c);
            }
        } else {
            out.push(c);
        }
        i += 1;
    }
    out
}

/// Names models commonly use for the same argument.
const ALIASES: &[(&str, &[&str])] = &[
    (
        "path",
        &["file", "file_path", "filepath", "filename", "file_name"],
    ),
    ("command", &["cmd", "shell", "script"]),
    ("query", &["q", "search", "pattern", "text"]),
    ("content", &["contents", "text", "body", "file_text"]),
    ("old", &["old_str", "old_string", "old_text", "search"]),
    (
        "new",
        &[
            "new_str",
            "new_string",
            "new_text",
            "replace",
            "replacement",
        ],
    ),
];

/// Check `input` against the tool's schema and coerce what is unambiguous: numbers and
/// booleans sent as strings, a list sent as a JSON string or a single value, a known alias of
/// a missing argument. On failure the message names every problem and shows the expected arguments.
pub fn coerce_arguments(tool: &ToolSpec, input: &Value) -> Result<Value, String> {
    let schema = &tool.input_schema;
    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let required: Vec<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let fail = |problems: Vec<String>| -> String {
        format!(
            "Invalid arguments for {}: {}. Expected: {}",
            tool.name,
            problems.join("; "),
            signature(tool)
        )
    };

    let mut obj: Map<String, Value> = match input {
        Value::Object(m) => m.clone(),
        Value::String(s) => match serde_json::from_str::<Value>(s)
            .ok()
            .or_else(|| repair_json(s))
        {
            Some(Value::Object(m)) => m,
            _ => return Err(fail(vec!["the arguments were not a JSON object".into()])),
        },
        Value::Null => Map::new(),
        _ => return Err(fail(vec!["the arguments were not a JSON object".into()])),
    };

    // Rename known aliases and near misses of missing arguments.
    let unknown: Vec<String> = obj
        .keys()
        .filter(|k| !props.contains_key(*k))
        .cloned()
        .collect();
    for u in unknown {
        let target = props.keys().filter(|p| !obj.contains_key(*p)).find(|p| {
            ALIASES
                .iter()
                .any(|(canon, al)| canon == p && al.contains(&u.as_str()))
                || edit_distance(&u.to_lowercase(), &p.to_lowercase()) <= 1
                || u.to_lowercase().replace(['_', '-'], "")
                    == p.to_lowercase().replace(['_', '-'], "")
        });
        if let Some(t) = target.cloned() {
            let v = obj.remove(&u).unwrap_or(Value::Null);
            obj.insert(t, v);
        }
    }

    let mut problems = Vec::new();
    for (name, prop) in &props {
        let Some(v) = obj.get(name).cloned() else {
            continue;
        };
        if v.is_null() && !required.contains(name) {
            obj.remove(name);
            continue;
        }
        match coerce_value(prop, &v) {
            Ok(c) => {
                obj.insert(name.clone(), c);
            }
            Err(e) => problems.push(format!("`{name}` {e}")),
        }
    }
    let missing: Vec<&String> = required.iter().filter(|r| !obj.contains_key(*r)).collect();
    if !missing.is_empty() {
        problems.push(format!(
            "missing {}",
            missing
                .iter()
                .map(|m| format!("`{m}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
        let extra: Vec<String> = obj
            .keys()
            .filter(|k| !props.contains_key(*k))
            .cloned()
            .collect();
        if !extra.is_empty() && !missing.is_empty() {
            problems.push(format!(
                "unknown {}",
                extra
                    .iter()
                    .map(|m| format!("`{m}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for e in extra {
            obj.remove(&e);
        }
    }
    if problems.is_empty() {
        Ok(Value::Object(obj))
    } else {
        Err(fail(problems))
    }
}

fn type_of(prop: &Value) -> Option<&str> {
    match prop.get("type") {
        Some(Value::String(s)) => Some(s.as_str()),
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).find(|t| *t != "null"),
        _ => None,
    }
}

fn coerce_value(prop: &Value, v: &Value) -> Result<Value, String> {
    let out = match type_of(prop) {
        Some("string") => match v {
            Value::String(_) => v.clone(),
            Value::Number(n) => Value::String(n.to_string()),
            Value::Bool(b) => Value::String(b.to_string()),
            _ => return Err("must be a string".into()),
        },
        Some("integer") => match v {
            Value::Number(n) if n.is_i64() || n.is_u64() => v.clone(),
            Value::Number(n) => match n.as_f64() {
                Some(f) if f.fract() == 0.0 => Value::from(f as i64),
                _ => return Err("must be an integer".into()),
            },
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .map(Value::from)
                .map_err(|_| "must be an integer".to_string())?,
            _ => return Err("must be an integer".into()),
        },
        Some("number") => match v {
            Value::Number(_) => v.clone(),
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(|f| serde_json::Number::from_f64(f).map(Value::Number))
                .ok_or("must be a number")?,
            _ => return Err("must be a number".into()),
        },
        Some("boolean") => match v {
            Value::Bool(_) => v.clone(),
            Value::String(s) if s.eq_ignore_ascii_case("true") => Value::Bool(true),
            Value::String(s) if s.eq_ignore_ascii_case("false") => Value::Bool(false),
            _ => return Err("must be true or false".into()),
        },
        Some("array") => {
            let arr = match v {
                Value::Array(a) => a.clone(),
                Value::String(s) => match serde_json::from_str::<Value>(s) {
                    Ok(Value::Array(a)) => a,
                    _ => vec![v.clone()],
                },
                Value::Null => Vec::new(),
                other => vec![other.clone()],
            };
            let items = prop.get("items");
            let mut out = Vec::with_capacity(arr.len());
            for (i, item) in arr.iter().enumerate() {
                match items {
                    Some(schema) => out.push(
                        coerce_value(schema, item).map_err(|e| format!("item {} {e}", i + 1))?,
                    ),
                    None => out.push(item.clone()),
                }
            }
            Value::Array(out)
        }
        Some("object") => match v {
            Value::Object(_) => v.clone(),
            Value::String(s) => match serde_json::from_str::<Value>(s)
                .ok()
                .or_else(|| repair_json(s))
            {
                Some(o @ Value::Object(_)) => o,
                _ => return Err("must be an object".into()),
            },
            _ => return Err("must be an object".into()),
        },
        _ => v.clone(),
    };
    if let Some(options) = prop.get("enum").and_then(Value::as_array) {
        if !options.contains(&out) {
            // A case or whitespace difference is still the same choice.
            if let Some(s) = out.as_str() {
                if let Some(m) = options
                    .iter()
                    .find(|o| o.as_str().is_some_and(|o| o.eq_ignore_ascii_case(s.trim())))
                {
                    return Ok(m.clone());
                }
            }
            return Err(format!("must be one of {}", Value::Array(options.clone())));
        }
    }
    if let (Some(min), Some(s)) = (prop.get("minLength").and_then(Value::as_u64), out.as_str()) {
        if (s.chars().count() as u64) < min {
            return Err("must not be empty".into());
        }
    }
    Ok(out)
}

/// A one-line rendering of a tool's arguments: `name(path: string, line?: integer)`.
pub fn signature(tool: &ToolSpec) -> String {
    let props = tool
        .input_schema
        .get("properties")
        .and_then(Value::as_object);
    let required: Vec<&str> = tool
        .input_schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut args = Vec::new();
    if let Some(props) = props {
        // Required arguments first, each group in name order.
        let mut names: Vec<&String> = props.keys().collect();
        names.sort_by_key(|n| (!required.contains(&n.as_str()), n.to_string()));
        for n in names {
            let p = &props[n];
            let ty = match p.get("enum").and_then(Value::as_array) {
                Some(e) => e
                    .iter()
                    .map(|v| v.to_string())
                    .collect::<Vec<_>>()
                    .join(" | "),
                None => type_of(p).unwrap_or("any").to_string(),
            };
            args.push(format!(
                "{n}{}: {ty}",
                if required.contains(&n.as_str()) {
                    ""
                } else {
                    "?"
                }
            ));
        }
    }
    format!("{}({})", tool.name, args.join(", "))
}

pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The offered tool whose name is closest to `name`, when one is close enough to be a typo.
pub fn closest_name<'a>(name: &str, offered: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let norm = |s: &str| s.to_lowercase().replace(['-', '.', ' '], "_");
    let n = norm(name);
    let mut best: Option<(&str, usize)> = None;
    for o in offered {
        let on = norm(o);
        let d = if on == n || on.ends_with(&format!("_{n}")) || n.ends_with(&format!("_{on}")) {
            0
        } else {
            edit_distance(&n, &on)
        };
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((o, d));
        }
    }
    best.filter(|(o, d)| *d <= (o.len() / 4).max(1))
        .map(|(o, _)| o)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> ToolSpec {
        ToolSpec {
            name: "view".into(),
            description: String::new(),
            input_schema: json!({"type":"object","properties":{"path":{"type":"string","minLength":1},"line":{"type":"integer"},"files":{"type":"array","items":{"type":"string"}},"mode":{"type":"string","enum":["a","b"]},"all":{"type":"boolean"}},"required":["path"],"additionalProperties":false}),
        }
    }

    #[test]
    fn repairs_common_damage() {
        assert_eq!(
            repair_json("```json\n{\"a\": 1,}\n```"),
            Some(json!({"a": 1}))
        );
        assert_eq!(repair_json("{\"a\": 1}{\"a\": 1}"), Some(json!({"a": 1})));
        assert_eq!(repair_json("{\"a\": 1}{\"a\": 2}"), None);
        assert_eq!(
            repair_json("{\"path\": \"x.py\", \"old\": \"abc"),
            Some(json!({"path": "x.py", "old": "abc"}))
        );
        assert_eq!(
            repair_json("Here you go: {\"a\": [1, 2,]}"),
            Some(json!({"a": [1, 2]}))
        );
        assert_eq!(repair_json("no json"), None);
    }

    #[test]
    fn coerces_types_and_aliases() {
        let out = coerce_arguments(&spec(), &json!({"file_path": "a.py", "line": "12", "files": "[\"x\"]", "mode": "A", "all": "true"})).unwrap();
        assert_eq!(
            out,
            json!({"path": "a.py", "line": 12, "files": ["x"], "mode": "a", "all": true})
        );
        let out = coerce_arguments(
            &spec(),
            &json!({"path": "a.py", "files": "one", "extra": 1}),
        )
        .unwrap();
        assert_eq!(out, json!({"path": "a.py", "files": ["one"]}));
        let out = coerce_arguments(&spec(), &json!("{\"path\": \"a.py\"}")).unwrap();
        assert_eq!(out, json!({"path": "a.py"}));
    }

    #[test]
    fn errors_name_the_problem_and_the_signature() {
        let e = coerce_arguments(&spec(), &json!({"line": "x"})).unwrap_err();
        assert!(e.contains("`line` must be an integer"), "{e}");
        assert!(e.contains("missing `path`"), "{e}");
        assert!(e.contains("view(path: string"), "{e}");
    }

    #[test]
    fn closest_tool_name() {
        let names = ["code_view", "code_edit", "shell_run"];
        assert_eq!(
            closest_name("code-view", names.iter().copied()),
            Some("code_view")
        );
        assert_eq!(
            closest_name("view", names.iter().copied()),
            Some("code_view")
        );
        assert_eq!(closest_name("browser", names.iter().copied()), None);
    }
}
