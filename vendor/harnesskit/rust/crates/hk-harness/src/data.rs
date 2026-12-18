//! The data environment: CSV files and SQLite databases, queried with SQL.
//!
//! CSV files become tables in an in-memory database; SQLite files are attached under their
//! file name. The connection is put in query-only mode, so no query can change the data:
//! that is enforced by the database, not by inspecting SQL text. Results are shown as a
//! small table with the total row count; long results are shortened by the kernel and kept
//! readable by handle.

use hk_kernel::tool::{Environment, ToolDef, ToolOutput, ToolSet, Touch};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;

/// A table: its qualified name, its columns as (name, declared type), and its row count.
pub type TableInfo = (String, Vec<(String, String)>, i64);
/// A query's columns, the rows shown, and the total row count.
pub type QueryResult = (Vec<String>, Vec<Vec<String>>, usize);

pub struct DataState {
    conn: Connection,
    /// (qualified table name, columns as (name, declared type), rows).
    pub tables: Vec<TableInfo>,
}

#[derive(Clone)]
pub struct DataEnv(pub Rc<RefCell<DataState>>);

/// Parse CSV (RFC 4180: quoted fields, doubled quotes, newlines inside quotes).
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                if !(row.len() == 1 && row[0].is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            other => field.push(other),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn ident(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('_').to_string();
    if cleaned.is_empty() {
        "col".into()
    } else if cleaned.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

fn show(v: ValueRef) -> String {
    match v {
        ValueRef::Null => "NULL".into(),
        ValueRef::Integer(i) => i.to_string(),
        ValueRef::Real(f) => {
            let s = format!("{f:.6}");
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        }
        ValueRef::Text(t) => {
            let s = String::from_utf8_lossy(t).replace('\n', "⏎");
            if s.chars().count() > 80 {
                format!("{}…", s.chars().take(80).collect::<String>())
            } else {
                s
            }
        }
        ValueRef::Blob(b) => format!("<{} bytes>", b.len()),
    }
}

impl DataEnv {
    /// Load every `.csv`, `.sqlite`, `.db` and `.sqlite3` file directly under `dir`.
    pub fn open(dir: &Path) -> Result<DataEnv, String> {
        let conn = Connection::open_in_memory_with_flags(
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(|e| e.to_string())?;
        let mut files: Vec<_> = fs::read_dir(dir)
            .map_err(|e| format!("data directory {}: {e}", dir.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for path in &files {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let stem = ident(
                &path
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default(),
            );
            if ext == "csv" {
                let text =
                    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
                load_csv(&conn, &stem, &text)?;
            } else if matches!(ext.as_str(), "sqlite" | "db" | "sqlite3") {
                let abs = fs::canonicalize(path).map_err(|e| e.to_string())?;
                conn.execute(
                    &format!(
                        "ATTACH DATABASE 'file:{}?mode=ro' AS \"{stem}\"",
                        abs.display().to_string().replace('\'', "''")
                    ),
                    [],
                )
                .map_err(|e| format!("{}: {e}", path.display()))?;
            }
        }
        conn.execute_batch("PRAGMA query_only = ON;")
            .map_err(|e| e.to_string())?;
        let mut st = DataState {
            conn,
            tables: Vec::new(),
        };
        st.tables = st.catalog()?;
        if st.tables.is_empty() {
            return Err(format!(
                "no .csv or SQLite files found in {}",
                dir.display()
            ));
        }
        Ok(DataEnv(Rc::new(RefCell::new(st))))
    }

    /// The schema with a few sample rows per table, within a character budget.
    pub fn describe(&self, max_chars: usize) -> String {
        let st = self.0.borrow();
        let mut out = String::new();
        for (name, cols, rows) in &st.tables {
            let mut block = format!(
                "Table {name} ({rows} rows)\n  columns: {}\n",
                cols.iter()
                    .map(|(c, t)| if t.is_empty() {
                        c.clone()
                    } else {
                        format!("{c} {t}")
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            if let Ok((_, sample, _)) = st.query(&format!("SELECT * FROM {name} LIMIT 3"), 3) {
                for r in sample {
                    block.push_str(&format!("  e.g. {}\n", r.join(" | ")));
                }
            }
            if out.len() + block.len() > max_chars {
                out.push_str(&format!(
                    "… and {} more table(s); call data_tables to list them.\n",
                    st.tables.len() - out.matches("Table ").count()
                ));
                break;
            }
            out.push_str(&block);
        }
        out.trim_end().to_string()
    }

    /// Run a query: Ok((columns, rows shown, total rows)) or the database's error.
    pub fn query(&self, sql: &str, max_rows: usize) -> Result<QueryResult, String> {
        self.0.borrow().query(sql, max_rows)
    }
}

fn load_csv(conn: &Connection, table: &str, text: &str) -> Result<(), String> {
    let rows = parse_csv(text);
    let Some(header) = rows.first() else {
        return Ok(());
    };
    let mut names: Vec<String> = Vec::new();
    for h in header {
        let mut n = ident(h);
        while names.contains(&n) {
            n.push('_');
        }
        names.push(n);
    }
    let body = &rows[1..];
    // A column is INTEGER or REAL when every value that is present parses as one.
    let types: Vec<&str> = (0..names.len())
        .map(|i| {
            let vals: Vec<&str> = body
                .iter()
                .filter_map(|r| r.get(i))
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .collect();
            if vals.is_empty() {
                "TEXT"
            } else if vals.iter().all(|v| v.parse::<i64>().is_ok()) {
                "INTEGER"
            } else if vals.iter().all(|v| v.parse::<f64>().is_ok()) {
                "REAL"
            } else {
                "TEXT"
            }
        })
        .collect();
    let cols = names
        .iter()
        .zip(&types)
        .map(|(n, t)| format!("\"{n}\" {t}"))
        .collect::<Vec<_>>()
        .join(", ");
    conn.execute(&format!("CREATE TABLE \"{table}\" ({cols})"), [])
        .map_err(|e| format!("table {table}: {e}"))?;
    let placeholders = vec!["?"; names.len()].join(", ");
    conn.execute_batch("BEGIN").map_err(|e| e.to_string())?;
    {
        let mut stmt = conn
            .prepare(&format!("INSERT INTO \"{table}\" VALUES ({placeholders})"))
            .map_err(|e| e.to_string())?;
        for r in body {
            let vals: Vec<rusqlite::types::Value> = (0..names.len())
                .map(|i| {
                    let v = r.get(i).map(|s| s.trim()).unwrap_or("");
                    if v.is_empty() {
                        rusqlite::types::Value::Null
                    } else {
                        match types[i] {
                            "INTEGER" => v
                                .parse::<i64>()
                                .map(rusqlite::types::Value::Integer)
                                .unwrap_or(rusqlite::types::Value::Null),
                            "REAL" => v
                                .parse::<f64>()
                                .map(rusqlite::types::Value::Real)
                                .unwrap_or(rusqlite::types::Value::Null),
                            _ => rusqlite::types::Value::Text(r[i].clone()),
                        }
                    }
                })
                .collect();
            stmt.execute(rusqlite::params_from_iter(vals))
                .map_err(|e| format!("table {table}: {e}"))?;
        }
    }
    conn.execute_batch("COMMIT").map_err(|e| e.to_string())
}

impl DataState {
    fn catalog(&self) -> Result<Vec<TableInfo>, String> {
        let mut out = Vec::new();
        let mut dbs = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare("PRAGMA database_list")
                .map_err(|e| e.to_string())?;
            let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
            while let Some(r) = rows.next().map_err(|e| e.to_string())? {
                let name: String = r.get(1).map_err(|e| e.to_string())?;
                if name != "temp" {
                    dbs.push(name);
                }
            }
        }
        for db in dbs {
            let mut names = Vec::new();
            {
                let mut stmt = self.conn.prepare(&format!("SELECT name FROM \"{db}\".sqlite_master WHERE type IN ('table','view') AND name NOT LIKE 'sqlite_%' ORDER BY name")).map_err(|e| e.to_string())?;
                let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
                while let Some(r) = rows.next().map_err(|e| e.to_string())? {
                    names.push(r.get::<_, String>(0).map_err(|e| e.to_string())?);
                }
            }
            for t in names {
                let qualified = if db == "main" {
                    format!("\"{t}\"")
                } else {
                    format!("\"{db}\".\"{t}\"")
                };
                let mut cols = Vec::new();
                {
                    let mut stmt = self
                        .conn
                        .prepare(&format!("PRAGMA \"{db}\".table_info(\"{t}\")"))
                        .map_err(|e| e.to_string())?;
                    let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
                    while let Some(r) = rows.next().map_err(|e| e.to_string())? {
                        cols.push((
                            r.get::<_, String>(1).map_err(|e| e.to_string())?,
                            r.get::<_, String>(2).unwrap_or_default(),
                        ));
                    }
                }
                let n: i64 = self
                    .conn
                    .query_row(&format!("SELECT COUNT(*) FROM {qualified}"), [], |r| {
                        r.get(0)
                    })
                    .unwrap_or(0);
                let shown = if db == "main" {
                    t.clone()
                } else {
                    format!("{db}.{t}")
                };
                out.push((shown, cols, n));
            }
        }
        Ok(out)
    }

    fn query(&self, sql: &str, max_rows: usize) -> Result<QueryResult, String> {
        let sql = sql.trim().trim_end_matches(';');
        let mut stmt = self.conn.prepare(sql).map_err(|e| e.to_string())?;
        let cols: Vec<String> = stmt.column_names().map(|c| c.to_string()).collect();
        let n = cols.len();
        let mut rows = stmt.query([]).map_err(|e| e.to_string())?;
        let mut shown = Vec::new();
        let mut total = 0usize;
        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            total += 1;
            if shown.len() < max_rows {
                shown.push(
                    (0..n)
                        .map(|i| r.get_ref(i).map(show).unwrap_or_default())
                        .collect(),
                );
            }
            if total >= 1_000_000 {
                break;
            }
        }
        Ok((cols, shown, total))
    }

    fn sql(&self, input: &Value) -> ToolOutput {
        let q = input.get("query").and_then(Value::as_str).unwrap_or("");
        if q.trim().is_empty() {
            return ToolOutput::err("Give a SQL `query`.");
        }
        match self.query(q, 50) {
            Ok((cols, rows, total)) => {
                if cols.is_empty() {
                    return ToolOutput::ok("The statement returned no columns.");
                }
                let mut out = format!("{}\n", cols.join(" | "));
                for r in &rows {
                    out.push_str(&format!("{}\n", r.join(" | ")));
                }
                out.push_str(&match total {
                    0 => "(no rows)".to_string(),
                    t if t > rows.len() => format!(
                        "[{} of {t} rows shown; aggregate or add LIMIT/WHERE to see what you need]",
                        rows.len()
                    ),
                    t => format!("[{t} row{}]", if t == 1 { "" } else { "s" }),
                });
                ToolOutput::ok(out)
            }
            Err(e) => {
                let hint = if e.contains("no such table") || e.contains("no such column") {
                    format!(
                        " Tables: {}.",
                        self.tables
                            .iter()
                            .map(|(t, c, _)| format!(
                                "{t}({})",
                                c.iter()
                                    .map(|(n, _)| n.as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ))
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                } else if e.contains("query_only")
                    || e.contains("readonly")
                    || e.contains("read-only")
                {
                    " The data is read-only: use SELECT.".to_string()
                } else {
                    String::new()
                };
                ToolOutput::err(format!("SQL error: {e}.{hint}"))
            }
        }
    }

    fn profile(&self, input: &Value) -> ToolOutput {
        let want = input
            .get("table")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_matches('"')
            .to_lowercase();
        let Some((name, cols, rows)) = self
            .tables
            .iter()
            .find(|(t, _, _)| t.to_lowercase() == want)
        else {
            return ToolOutput::err(format!(
                "No table named {want}. Tables: {}.",
                self.tables
                    .iter()
                    .map(|(t, _, _)| t.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        };
        let q = if name.contains('.') {
            name.split('.')
                .map(|p| format!("\"{p}\""))
                .collect::<Vec<_>>()
                .join(".")
        } else {
            format!("\"{name}\"")
        };
        let mut out = format!("Table {name}: {rows} rows\n");
        for (c, ty) in cols.iter().take(40) {
            let stats = self.query(&format!("SELECT COUNT(*) - COUNT(\"{c}\"), COUNT(DISTINCT \"{c}\"), MIN(\"{c}\"), MAX(\"{c}\") FROM {q}"), 1);
            let top = self.query(&format!("SELECT \"{c}\", COUNT(*) AS n FROM {q} WHERE \"{c}\" IS NOT NULL GROUP BY 1 ORDER BY n DESC, 1 LIMIT 5"), 5);
            if let Ok((_, s, _)) = stats {
                let s = &s[0];
                out.push_str(&format!(
                    "- {c} {ty}: {} null, {} distinct, min {}, max {}",
                    s[0], s[1], s[2], s[3]
                ));
                if let Ok((_, t, _)) = top {
                    let distinct: usize = s[1].parse().unwrap_or(0);
                    if distinct <= 50 || ty == "TEXT" {
                        out.push_str(&format!(
                            "; most common: {}",
                            t.iter()
                                .map(|r| format!("{} ({})", r[0], r[1]))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    }
                }
                out.push('\n');
            }
        }
        ToolOutput::ok(out.trim_end().to_string())
    }
}

impl ToolSet for DataEnv {
    fn defs(&self) -> Vec<ToolDef> {
        vec![
            ToolDef::new("data_tables", "List every table with its columns and row count.", json!({"type":"object","properties":{},"additionalProperties":false})).read_only(),
            ToolDef::new("data_profile", "Describe one table's columns: nulls, distinct values, minimum, maximum and the most common values. Use it before filtering on a column, to see how its values are written.", json!({"type":"object","properties":{"table":{"type":"string","minLength":1}},"required":["table"],"additionalProperties":false})).read_only(),
            ToolDef::new("data_sql", "Run one SQLite SELECT query and see up to 50 rows and the total row count. The data is read-only. Aggregate in SQL instead of reading many rows.", json!({"type":"object","properties":{"query":{"type":"string","minLength":1}},"required":["query"],"additionalProperties":false})).read_only(),
        ]
    }
    fn call(&mut self, name: &str, input: &Value) -> ToolOutput {
        let st = self.0.borrow();
        match name {
            "data_tables" => ToolOutput::ok(
                st.tables
                    .iter()
                    .map(|(t, c, n)| {
                        format!(
                            "{t} ({n} rows): {}",
                            c.iter()
                                .map(|(name, ty)| format!("{name} {ty}").trim().to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            "data_profile" => st.profile(input),
            "data_sql" => st.sql(input),
            _ => ToolOutput::err(format!("Unknown tool: {name}")),
        }
    }
    fn touch(&self, name: &str, input: &Value) -> Option<Touch> {
        // The same query read again makes the earlier copy redundant.
        match name {
            "data_profile" => Some(Touch::Read(format!(
                "profile:{}",
                input.get("table").and_then(Value::as_str).unwrap_or("")
            ))),
            "data_tables" => Some(Touch::Read("tables".into())),
            _ => None,
        }
    }
}

impl Environment for DataEnv {
    fn name(&self) -> String {
        "data".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_parsing_handles_quotes_and_newlines() {
        let rows = parse_csv("a,b\n1,\"x, y\"\n2,\"line\nbreak \"\"q\"\"\"\n\n3,\n");
        assert_eq!(
            rows,
            vec![
                vec!["a", "b"],
                vec!["1", "x, y"],
                vec!["2", "line\nbreak \"q\""],
                vec!["3", ""]
            ]
        );
    }

    #[test]
    fn loads_csv_types_queries_and_refuses_writes() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("orders.csv"), "id,customer,amount,order date\n1,ana,10.5,2026-01-02\n2,ben,4,2026-01-03\n3,ana,,2026-02-01\n").unwrap();
        let mut d = DataEnv::open(dir.path()).unwrap();
        let tables = d.call("data_tables", &json!({})).text();
        assert_eq!(
            tables,
            "orders (3 rows): id INTEGER, customer TEXT, amount REAL, order_date TEXT"
        );
        let out = d.call("data_sql", &json!({"query": "SELECT customer, SUM(amount) AS total FROM orders GROUP BY 1 ORDER BY 1;"})).text();
        assert_eq!(out, "customer | total\nana | 10.5\nben | 4\n[2 rows]");
        let err = d.call("data_sql", &json!({"query": "DELETE FROM orders"}));
        assert!(
            err.is_error && err.text().contains("read-only"),
            "{}",
            err.text()
        );
        let err = d.call("data_sql", &json!({"query": "SELECT * FROM order"}));
        assert!(err.is_error);
        let err = d
            .call("data_sql", &json!({"query": "SELECT total FROM orders"}))
            .text();
        assert!(
            err.contains("orders(id, customer, amount, order_date)"),
            "{err}"
        );
        let p = d.call("data_profile", &json!({"table": "orders"})).text();
        assert!(
            p.contains("- amount REAL: 1 null, 2 distinct, min 4, max 10.5")
                && p.contains("most common: ana (2), ben (1)"),
            "{p}"
        );
        assert!(d
            .describe(2000)
            .contains("e.g. 1 | ana | 10.5 | 2026-01-02"));
    }
}
