//! Queries: locate, symbol, expand, slice and map.
//!
//! `locate` is the method that won the retrieval lab (design doc 20): three rankings fused by
//! reciprocal rank (k = 60):
//! - **lexical**: BM25 over units (identifier-aware terms);
//! - **path**: BM25 over each file's path and defined names, plus a strong boost for files the
//!   query names (a path or a dotted module);
//! - **graph**: personalized PageRank over the unit graph, seeded by definitions the query names,
//!   files it names, and the top lexical hits.
//!
//! Test files are moved after non-test files within the top 50 of every list.

use crate::engine::{Engine, SourceText};
use crate::error::{Error, Result};
use crate::model::{split_unit_id, EdgeKind, UnitKind, MODULE_NAME};
use crate::text::{estimate_tokens, tokenize};
use crate::ENGINE_VERSION;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock};

const RRF_K: f64 = 60.0;
const DAMPING: f64 = 0.85;
/// Push threshold for PageRank: residual mass below this times a node's degree is not spread.
const PPR_EPSILON: f64 = 1e-6;
const LEXICAL_POOL: usize = 300;
const PATH_POOL: usize = 200;
const FUSION_FILES: usize = 100;
const FUSION_UNITS: usize = 200;
const SEED_HITS: usize = 20;
const DEMOTE_WINDOW: usize = 50;
const NAMED_FILE_BOOST: f64 = 25.0;
const MAX_DEFS_PER_MENTION: usize = 10;

static IDENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`([^`\n]{2,80})`|([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+)|\b([A-Z][a-z0-9]+[A-Z][A-Za-z0-9]*)\b|\b([a-z][a-z0-9]*_[a-z0-9_]+)\b").expect("valid regex")
});
static FRAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"File "([^"]+)", line \d+, in (\w+)"#).expect("valid regex"));
static SPLIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^A-Za-z0-9_.]+").expect("valid regex"));

/// Limits for [`Engine::locate`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct LocateOptions {
    /// Files to return. Default 20.
    pub max_files: usize,
    /// Units to return. Default 30.
    pub max_units: usize,
}

impl Default for LocateOptions {
    fn default() -> Self {
        LocateOptions {
            max_files: 20,
            max_units: 30,
        }
    }
}

/// 1-based rank of a hit in each ranking that contributed to it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Sources {
    /// Rank in the lexical (BM25 over units) list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical: Option<u32>,
    /// Rank in the path (file name and defined names) list. Files only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<u32>,
    /// Rank in the graph (PageRank) list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<u32>,
}

/// A ranked file.
#[derive(Debug, Clone, Serialize)]
pub struct FileHit {
    /// Workspace-relative path.
    pub path: String,
    /// Fused score (higher is better; only the order is meaningful).
    pub score: f64,
    /// Whether it is a test file.
    pub is_test: bool,
    /// Where the hit came from.
    pub sources: Sources,
}

/// A unit in a result.
#[derive(Debug, Clone, Serialize)]
pub struct UnitHit {
    /// Public id (`path::qualname`).
    pub id: String,
    /// File.
    pub path: String,
    /// Kind of unit.
    pub kind: UnitKind,
    /// Dotted name within the file.
    pub qualname: String,
    /// First line (1-based).
    pub start_line: u32,
    /// Last line (1-based, inclusive).
    pub end_line: u32,
    /// One-line signature.
    pub signature: String,
    /// Docstring summary.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub doc: String,
    /// Hash of the unit's source text (16 hex digits); changes whenever the unit's code does.
    pub hash: String,
    /// Fused score, for ranked results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Where the hit came from, for ranked results.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Sources>,
}

/// The answer to [`Engine::locate`].
#[derive(Debug, Clone, Serialize)]
pub struct LocateResult {
    /// Engine version.
    pub engine_version: &'static str,
    /// Hash of the indexed content the answer was computed on.
    pub index_hash: String,
    /// Identifiers in the query that name definitions in the index.
    pub mentions: Vec<String>,
    /// Files, best first.
    pub files: Vec<FileHit>,
    /// Units, best first.
    pub units: Vec<UnitHit>,
}

/// Edge direction for [`Engine::expand`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Follow edges from the unit (what it contains, calls, imports, derives from).
    Out,
    /// Follow edges into the unit (its container, callers, importers, subclasses).
    In,
    /// Both.
    #[default]
    Both,
}

/// A unit reached by [`Engine::expand`].
#[derive(Debug, Clone, Serialize)]
pub struct ExpandHit {
    /// The unit reached.
    pub unit: UnitHit,
    /// The unit it was reached from.
    pub via: String,
    /// The edge followed.
    pub edge: EdgeKind,
    /// Whether the edge was followed forwards ("out") or backwards ("in").
    pub direction: Direction,
    /// Distance from the start units.
    pub hops: u32,
}

/// How much of a unit [`Engine::slice`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SliceForm {
    /// Kind, qualname and location.
    Name,
    /// Signature and docstring summary.
    Signature,
    /// Signature, docstring and the signatures of everything nested in it.
    Skeleton,
    /// The unit's source.
    Body,
    /// The whole file.
    File,
}

/// The answer to [`Engine::slice`].
#[derive(Debug, Clone, Serialize)]
pub struct SliceResult {
    /// Unit id.
    pub id: String,
    /// File.
    pub path: String,
    /// Form returned.
    pub form: SliceForm,
    /// First line the text covers.
    pub start_line: u32,
    /// Last line the text covers.
    pub end_line: u32,
    /// The text.
    pub text: String,
    /// Estimated tokens of `text`.
    pub tokens: usize,
    /// True when `max_tokens` cut the text.
    pub truncated: bool,
    /// True when the file changed on disk since it was indexed (lines may have moved; refresh).
    pub stale: bool,
}

/// The answer to [`Engine::map`].
#[derive(Debug, Clone, Serialize)]
pub struct MapResult {
    /// Engine version.
    pub engine_version: &'static str,
    /// Hash of the indexed content.
    pub index_hash: String,
    /// The outline: files in rank order, each with its ranked units as `line: signature`.
    pub text: String,
    /// Ids of the units included, in rank order.
    pub units: Vec<String>,
    /// Estimated tokens of `text`.
    pub tokens: usize,
    /// True when the budget stopped the outline before the ranking ran out.
    pub truncated: bool,
}

/// A fused ranking, cached per query until the index changes.
#[derive(Debug)]
pub(crate) struct Ranked {
    mentions: Vec<String>,
    files: Vec<(u32, f64, Sources)>,
    units: Vec<(u32, f64, Sources)>,
}

fn rrf(lists: &[&[u32]], key: impl Fn(u32) -> String) -> Vec<(u32, f64)> {
    let mut score: HashMap<u32, f64> = HashMap::new();
    for l in lists {
        for (i, &x) in l.iter().enumerate() {
            *score.entry(x).or_insert(0.0) += 1.0 / (RRF_K + i as f64 + 1.0);
        }
    }
    let mut v: Vec<(u32, f64, String)> = score.into_iter().map(|(x, s)| (x, s, key(x))).collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
    v.into_iter().map(|(x, s, _)| (x, s)).collect()
}

fn rank_of(list: &[u32]) -> HashMap<u32, u32> {
    list.iter()
        .enumerate()
        .map(|(i, &x)| (x, i as u32 + 1))
        .collect()
}

/// Move test items after the rest within the first `DEMOTE_WINDOW`, keeping order otherwise.
fn demote(items: Vec<u32>, is_test: impl Fn(u32) -> bool) -> Vec<u32> {
    let w = items.len().min(DEMOTE_WINDOW);
    let (top, rest) = items.split_at(w);
    let mut out: Vec<u32> = top.iter().copied().filter(|&x| !is_test(x)).collect();
    out.extend(top.iter().copied().filter(|&x| is_test(x)));
    out.extend_from_slice(rest);
    out
}

/// Identifiers and dotted paths a query mentions.
fn mentions(query: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut names = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for c in IDENT.captures_iter(query) {
        let Some(t) = (1..=4).find_map(|i| c.get(i)) else {
            continue;
        };
        for part in SPLIT.split(t.as_str()) {
            if part.is_empty() {
                continue;
            }
            for p in part.split('.') {
                if p.len() > 2 {
                    names.insert(p.to_string());
                }
            }
            if part.contains('.') {
                paths.insert(part.to_string());
            }
        }
    }
    for c in FRAME.captures_iter(query) {
        names.insert(c[2].to_string());
        paths.insert(c[1].to_string());
    }
    (names, paths)
}

impl Engine {
    fn hit(&self, g: u32, score: Option<f64>, sources: Option<Sources>) -> UnitHit {
        let b = &self.built;
        let u = self.unit(b, g);
        let f = self.file_of(g);
        UnitHit {
            id: b.unit_ids[g as usize].clone(),
            path: f.path.clone(),
            kind: u.kind,
            qualname: u.qualname.clone(),
            start_line: u.span.start_line,
            end_line: u.span.end_line,
            signature: u.signature.clone(),
            doc: u.doc.clone(),
            hash: format!("{:016x}", u.hash),
            score,
            sources,
        }
    }

    fn unit_is_test(&self, g: u32) -> bool {
        self.built.file_is_test[self.built.units[g as usize].file as usize]
    }

    /// The ranking for `query`, from the read cache when this index already ranked it.
    pub(crate) fn ranked(&self, query: &str) -> Arc<Ranked> {
        let key = query.to_string();
        if let Some(r) = self
            .caches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .rank
            .get(&key)
        {
            return r;
        }
        let r = Arc::new(self.rank(query));
        self.caches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .rank
            .insert(key, r.clone(), 1);
        r
    }

    fn rank(&self, query: &str) -> Ranked {
        let mut prof = crate::profile::Timer::start("rank");
        let b = &self.built;
        let mut seen = HashSet::new();
        let q: Vec<(String, u32)> = tokenize(query)
            .into_iter()
            .filter(|t| seen.insert(t.clone()))
            .filter_map(|t| self.terms.get(&t).map(|id| (t, id)))
            .collect();

        // Lexical over units.
        let lex_hits = b.unit_bm25.search(&q, LEXICAL_POOL);
        let lexical = demote(lex_hits.iter().map(|h| h.1).collect(), |g| {
            self.unit_is_test(g)
        });
        prof.lap("lexical");

        // Path: file names and defined names, plus files the query names.
        let mut path_score: BTreeMap<u32, f64> = b
            .file_bm25
            .search(&q, PATH_POOL)
            .into_iter()
            .map(|(s, f)| (f, s))
            .collect();
        let lower = query.to_lowercase();
        for (fi, f) in self.files.iter().enumerate() {
            let stem = f.path.rsplit_once('.').map_or(f.path.as_str(), |(s, _)| s);
            let dotted = stem.replace('/', ".");
            let dotted = dotted.strip_suffix(".__init__").unwrap_or(&dotted);
            if lower.contains(&f.path.to_lowercase())
                || (dotted.contains('.') && lower.contains(&dotted.to_lowercase()))
            {
                *path_score.entry(fi as u32).or_insert(0.0) += NAMED_FILE_BOOST;
            }
        }
        let mut path_list: Vec<(u32, f64)> = path_score.into_iter().collect();
        path_list.sort_by(|a, b2| {
            b2.1.total_cmp(&a.1).then_with(|| {
                self.files[a.0 as usize]
                    .path
                    .cmp(&self.files[b2.0 as usize].path)
            })
        });
        let path_files = demote(path_list.into_iter().map(|x| x.0).collect(), |f| {
            b.file_is_test[f as usize]
        });

        prof.lap("path");
        // Graph: seeds from mentioned definitions, named files and the top lexical hits.
        let (names, paths) = mentions(query);
        let mut seeds: BTreeMap<u32, f64> = BTreeMap::new();
        let mut matched = Vec::new();
        for n in &names {
            let Some(id) = self.names.get(n) else {
                continue;
            };
            let Some(defs) = b.defs_by_name.get(&id) else {
                continue;
            };
            if defs.is_empty() || defs.len() > MAX_DEFS_PER_MENTION {
                continue;
            }
            matched.push(n.clone());
            for &g in defs {
                *seeds.entry(g).or_insert(0.0) += 2.0 / defs.len() as f64;
            }
        }
        for p in &paths {
            let pp = p.replace('.', "/");
            for (fi, f) in self.files.iter().enumerate() {
                let stem = f.path.rsplit_once('.').map_or(f.path.as_str(), |(s, _)| s);
                if f.path.ends_with(p.as_str())
                    || stem.ends_with(&pp)
                    || f.path.ends_with(&format!("{pp}/__init__.py"))
                {
                    *seeds.entry(b.file_first[fi]).or_insert(0.0) += 2.0;
                }
            }
        }
        if let Some(&(top, _)) = lex_hits.first() {
            if top > 0.0 {
                for &(s, g) in lex_hits.iter().take(SEED_HITS) {
                    *seeds.entry(g).or_insert(0.0) += s / top;
                }
            }
        }
        let seed_list: Vec<(u32, f64)> = seeds.into_iter().collect();
        prof.lap("seeds");
        let pr = b
            .graph
            .personalized_pagerank(&seed_list, DAMPING, PPR_EPSILON);
        prof.lap("pagerank");
        let mut graph_units: Vec<u32> = (0..pr.len() as u32)
            .filter(|&g| pr[g as usize] > 0.0)
            .collect();
        graph_units.sort_by(|&a, &c| {
            pr[c as usize]
                .total_cmp(&pr[a as usize])
                .then_with(|| b.unit_ids[a as usize].cmp(&b.unit_ids[c as usize]))
        });
        let graph = demote(graph_units, |g| self.unit_is_test(g));

        prof.lap("graph_sort");
        let files_of = |units: &[u32]| -> Vec<u32> {
            let mut seen = HashSet::new();
            units
                .iter()
                .map(|&g| b.units[g as usize].file)
                .filter(|f| seen.insert(*f))
                .collect()
        };
        let lex_files = files_of(&lexical);
        let graph_files = files_of(&graph);

        let cap = |v: &[u32], n: usize| v[..v.len().min(n)].to_vec();
        let fused_files = rrf(
            &[
                &cap(&path_files, FUSION_FILES),
                &cap(&lex_files, FUSION_FILES),
                &cap(&graph_files, FUSION_FILES),
            ],
            |f| self.files[f as usize].path.clone(),
        );
        let fused_units = rrf(
            &[&cap(&lexical, FUSION_UNITS), &cap(&graph, FUSION_UNITS)],
            |g| b.unit_ids[g as usize].clone(),
        );
        let file_scores: HashMap<u32, f64> = fused_files.iter().copied().collect();
        let unit_scores: HashMap<u32, f64> = fused_units.iter().copied().collect();
        let files = demote(fused_files.iter().map(|x| x.0).collect(), |f| {
            b.file_is_test[f as usize]
        });
        let units = demote(fused_units.iter().map(|x| x.0).collect(), |g| {
            self.unit_is_test(g)
        });

        let (r_path, r_lexf, r_graphf) = (
            rank_of(&path_files),
            rank_of(&lex_files),
            rank_of(&graph_files),
        );
        let (r_lex, r_graph) = (rank_of(&lexical), rank_of(&graph));
        prof.lap("fusion");
        Ranked {
            mentions: matched,
            files: files
                .into_iter()
                .map(|f| {
                    (
                        f,
                        file_scores[&f],
                        Sources {
                            lexical: r_lexf.get(&f).copied(),
                            path: r_path.get(&f).copied(),
                            graph: r_graphf.get(&f).copied(),
                        },
                    )
                })
                .collect(),
            units: units
                .into_iter()
                .map(|g| {
                    (
                        g,
                        unit_scores[&g],
                        Sources {
                            lexical: r_lex.get(&g).copied(),
                            path: None,
                            graph: r_graph.get(&g).copied(),
                        },
                    )
                })
                .collect(),
        }
    }

    /// Find the files and units a natural-language query (an issue, a task, a question) is about.
    pub fn locate(&self, query: &str, opts: &LocateOptions) -> LocateResult {
        let r = self.ranked(query);
        LocateResult {
            engine_version: ENGINE_VERSION,
            index_hash: self.built.index_hash.clone(),
            mentions: r.mentions.clone(),
            files: r
                .files
                .iter()
                .take(opts.max_files)
                .map(|&(f, s, src)| FileHit {
                    path: self.files[f as usize].path.clone(),
                    score: s,
                    is_test: self.built.file_is_test[f as usize],
                    sources: src,
                })
                .collect(),
            units: r
                .units
                .iter()
                .take(opts.max_units)
                .map(|&(g, s, src)| self.hit(g, Some(s), Some(src)))
                .collect(),
        }
    }

    /// Definitions matching `name`: a unit id (`path::qualname`), a qualname (`Class.method`), a
    /// bare name (`method`), or a dotted module path (`pkg.mod.Class.method`). Non-test files first,
    /// then by path and line.
    pub fn symbol(&self, name: &str, limit: usize) -> Vec<UnitHit> {
        let b = &self.built;
        let name = name.trim();
        let mut found: BTreeSet<u32> = BTreeSet::new();
        if let Some(&g) = b.id_index.get(name) {
            found.insert(g);
        }
        if let Some(v) = b.by_qualname.get(name) {
            found.extend(
                v.iter()
                    .copied()
                    .filter(|&g| self.unit(b, g).kind != UnitKind::Module),
            );
        }
        if let Some(id) = self.names.get(name) {
            if let Some(v) = b.defs_by_name.get(&id) {
                found.extend(v.iter().copied());
            }
        }
        let parts: Vec<&str> = name.split('.').collect();
        for k in 1..=parts.len() {
            let module = parts[..k].join("/");
            let qual = if k == parts.len() {
                MODULE_NAME.to_string()
            } else {
                parts[k..].join(".")
            };
            for path in [format!("{module}.py"), format!("{module}/__init__.py")] {
                if let Some(&g) = b.id_index.get(&format!("{path}::{qual}")) {
                    found.insert(g);
                }
            }
        }
        let mut v: Vec<u32> = found.into_iter().collect();
        v.sort_by(|&a, &c| {
            let (ua, uc) = (self.unit(b, a), self.unit(b, c));
            (
                self.unit_is_test(a),
                &self.file_of(a).path,
                ua.span.start_line,
            )
                .cmp(&(
                    self.unit_is_test(c),
                    &self.file_of(c).path,
                    uc.span.start_line,
                ))
        });
        v.into_iter()
            .take(limit)
            .map(|g| self.hit(g, None, None))
            .collect()
    }

    /// Units connected to `ids` by `edges` (all kinds when empty), up to `hops` away, nearest
    /// first, at most `limit`.
    pub fn expand(
        &self,
        ids: &[String],
        edges: &[EdgeKind],
        direction: Direction,
        hops: u32,
        limit: usize,
    ) -> Result<Vec<ExpandHit>> {
        if !(1..=5).contains(&hops) {
            return Err(Error::InvalidArgument(format!(
                "hops must be between 1 and 5, got {hops}"
            )));
        }
        let b = &self.built;
        let mut start = Vec::new();
        for id in ids {
            start.push(
                *b.id_index
                    .get(id)
                    .ok_or_else(|| Error::UnknownUnit(id.clone()))?,
            );
        }
        let allowed = |k: EdgeKind| edges.is_empty() || edges.contains(&k);
        let mut visited: HashSet<u32> = start.iter().copied().collect();
        let mut frontier: Vec<u32> = start;
        frontier.sort_unstable();
        frontier.dedup();
        let mut out = Vec::new();
        for h in 1..=hops {
            let mut next = Vec::new();
            for &u in &frontier {
                let mut step = |v: u32, kind: EdgeKind, dir: Direction| {
                    if allowed(kind) && visited.insert(v) {
                        next.push(v);
                        out.push((v, u, kind, dir, h));
                    }
                };
                if direction != Direction::In {
                    for &(v, k) in b.graph.outgoing(u) {
                        step(v, k, Direction::Out);
                    }
                }
                if direction != Direction::Out {
                    for &(v, k) in b.graph.incoming(u) {
                        step(v, k, Direction::In);
                    }
                }
                if out.len() >= limit {
                    break;
                }
            }
            if out.len() >= limit {
                break;
            }
            next.sort_unstable();
            frontier = next;
        }
        Ok(out
            .into_iter()
            .take(limit)
            .map(|(v, from, kind, dir, h)| ExpandHit {
                unit: self.hit(v, None, None),
                via: b.unit_ids[from as usize].clone(),
                edge: kind,
                direction: dir,
                hops: h,
            })
            .collect())
    }

    /// The text of a unit in the requested form, cut to `max_tokens` (at a line boundary).
    pub fn slice(
        &self,
        id: &str,
        form: SliceForm,
        max_tokens: Option<usize>,
    ) -> Result<SliceResult> {
        let b = &self.built;
        let &g = b
            .id_index
            .get(id)
            .ok_or_else(|| Error::UnknownUnit(id.to_string()))?;
        let u = self.unit(b, g);
        let f = self.file_of(g);
        let (path, qual) = split_unit_id(id).ok_or_else(|| Error::UnknownUnit(id.to_string()))?;
        let loc = |line: u32| format!("{path}:{line}");
        let (mut start, mut end, mut stale) = (u.span.start_line, u.span.end_line, false);
        let mut text: String;
        match form {
            SliceForm::Name => text = format!("{} {} ({})", u.kind, qual, loc(u.span.start_line)),
            SliceForm::Signature => {
                text = u.signature.clone();
                if !u.doc.is_empty() {
                    text.push('\n');
                    text.push_str(&u.doc);
                }
            }
            SliceForm::Skeleton => text = self.skeleton(g),
            SliceForm::Body | SliceForm::File => {
                let src = self.source(&f.path)?;
                stale = src.hash != f.hash;
                let all = src.text.as_str();
                if form == SliceForm::File {
                    text = all.to_string();
                    start = 1;
                    end = text.lines().count().max(1) as u32;
                } else {
                    let lines: Vec<&str> = all.lines().collect();
                    let (a, z) = (
                        u.span.start_line as usize - 1,
                        (u.span.end_line as usize).min(lines.len()),
                    );
                    text = if a < z {
                        lines[a..z].join("\n")
                    } else {
                        String::new()
                    };
                }
            }
        }
        let mut truncated = false;
        if let Some(max) = max_tokens {
            if estimate_tokens(&text) > max {
                let budget = max * 4;
                let mut cut = String::with_capacity(budget);
                let mut n = 0u32;
                for line in text.lines() {
                    if cut.len() + line.len() + 1 > budget {
                        break;
                    }
                    cut.push_str(line);
                    cut.push('\n');
                    n += 1;
                }
                if matches!(form, SliceForm::Body | SliceForm::File) {
                    end = start + n.saturating_sub(1);
                }
                text = cut;
                truncated = true;
            }
        }
        Ok(SliceResult {
            id: id.to_string(),
            path: f.path.clone(),
            form,
            start_line: start,
            end_line: end,
            tokens: estimate_tokens(&text),
            text,
            truncated,
            stale,
        })
    }

    /// Signature and doc of a unit, then every unit nested in it, indented by depth.
    fn skeleton(&self, g: u32) -> String {
        let b = &self.built;
        let r = b.units[g as usize];
        let f = &self.files[r.file as usize];
        let root = &f.units[r.local as usize];
        let mut depth: HashMap<u32, usize> = HashMap::new();
        depth.insert(r.local, 0);
        let mut out = format!("{}: {}", root.span.start_line, root.signature);
        if !root.doc.is_empty() {
            out.push_str(&format!("\n    \"{}\"", root.doc));
        }
        // Units are in source order and parents precede children, so one pass finds the subtree.
        for (li, u) in f.units.iter().enumerate().skip(r.local as usize + 1) {
            let Some(p) = u.parent else { continue };
            let Some(&d) = depth.get(&p) else { continue };
            depth.insert(li as u32, d + 1);
            out.push_str(&format!(
                "\n{}{}: {}",
                "    ".repeat(d + 1),
                u.span.start_line,
                u.signature
            ));
        }
        out
    }

    /// The current text of a workspace file, from the read cache when its size and modification
    /// time are unchanged since it was last read.
    fn source(&self, path: &str) -> Result<Arc<SourceText>> {
        let abs = self.root.join(path);
        let meta = std::fs::metadata(&abs).map_err(|e| Error::io("stat", &abs, e))?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        let key = path.to_string();
        {
            let mut c = self.caches.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(hit) = c.source.get(&key) {
                if hit.size == meta.len() && hit.mtime_ns == mtime_ns && mtime_ns != 0 {
                    return Ok(hit);
                }
            }
        }
        let bytes = std::fs::read(&abs).map_err(|e| Error::io("read", &abs, e))?;
        let src = Arc::new(SourceText {
            size: bytes.len() as u64,
            mtime_ns,
            hash: Sha256::digest(&bytes).into(),
            text: String::from_utf8_lossy(&bytes).into_owned(),
        });
        let weight = src.text.len();
        self.caches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .source
            .insert(key, src.clone(), weight);
        Ok(src)
    }

    /// The innermost units covering each 1-based, inclusive line range of `path` (for mapping a
    /// diff or a stack trace to units). The module unit stands for lines outside every
    /// definition. Each unit appears once, in order of first match.
    pub fn units_at(&self, path: &str, ranges: &[(u32, u32)]) -> Result<Vec<UnitHit>> {
        let b = &self.built;
        let &fi = b
            .file_index
            .get(path)
            .ok_or_else(|| Error::InvalidArgument(format!("{path} is not in the index")))?;
        let f = &self.files[fi as usize];
        let first = b.file_first[fi as usize];
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for &(lo, hi) in ranges {
            let (lo, hi) = (lo.min(hi), lo.max(hi));
            // Every overlapping unit; the innermost ones are those no other overlapping unit
            // nests inside. Units are in source order and parents precede children.
            let overlapping: Vec<usize> = f
                .units
                .iter()
                .enumerate()
                .filter(|(_, u)| {
                    u.kind != UnitKind::Module && u.span.start_line <= hi && u.span.end_line >= lo
                })
                .map(|(i, _)| i)
                .collect();
            let parents: HashSet<u32> = overlapping
                .iter()
                .filter_map(|&i| f.units[i].parent)
                .collect();
            let mut inner: Vec<u32> = overlapping
                .iter()
                .filter(|&&i| !parents.contains(&(i as u32)))
                .map(|&i| first + i as u32)
                .collect();
            if inner.is_empty() {
                inner.push(first);
            }
            for g in inner {
                if seen.insert(g) {
                    out.push(self.hit(g, None, None));
                }
            }
        }
        Ok(out)
    }

    /// Hash of a unit's source text (16 hex digits), or None when the unit is not in the index.
    pub fn unit_hash(&self, id: &str) -> Option<String> {
        let &g = self.built.id_index.get(id)?;
        Some(format!("{:016x}", self.unit(&self.built, g).hash))
    }

    /// SHA-256 of an indexed file's content (64 hex digits), or None when it is not indexed.
    pub fn file_hash(&self, path: &str) -> Option<String> {
        let &fi = self.built.file_index.get(path)?;
        Some(
            self.files[fi as usize]
                .hash
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }

    /// Where a unit that is no longer in the index most likely went: the single unit with the
    /// same qualname in another file, or else the single unit in the same file with the same last
    /// name segment. None when the unit still exists or the answer is ambiguous.
    pub fn relocate(&self, id: &str) -> Option<String> {
        let b = &self.built;
        if b.id_index.contains_key(id) {
            return None;
        }
        let (path, qual) = split_unit_id(id)?;
        if let Some(v) = b.by_qualname.get(qual) {
            if v.len() == 1 {
                return Some(b.unit_ids[v[0] as usize].clone());
            }
        }
        let last = qual.rsplit('.').next()?;
        let &fi = b.file_index.get(path)?;
        let f = &self.files[fi as usize];
        let first = b.file_first[fi as usize];
        let same: Vec<u32> = f
            .units
            .iter()
            .enumerate()
            .filter(|(_, u)| {
                u.kind != UnitKind::Module && u.qualname.rsplit('.').next() == Some(last)
            })
            .map(|(i, _)| first + i as u32)
            .collect();
        (same.len() == 1).then(|| b.unit_ids[same[0] as usize].clone())
    }

    /// A query-free outline of the workspace for orienting in a new repository: files in path
    /// order (non-test files first), each with the names of its top-level definitions
    /// (`path: Name, other_name, …`, at most 12 per file), until `budget_tokens` is used.
    pub fn outline(&self, budget_tokens: usize) -> MapResult {
        let b = &self.built;
        let mut order: Vec<usize> = (0..self.files.len()).collect();
        order.sort_by_key(|&fi| (b.file_is_test[fi], self.files[fi].path.as_str()));
        let mut text = String::new();
        let mut units = Vec::new();
        let mut truncated = false;
        let mut used = 0usize;
        for fi in order {
            let f = &self.files[fi];
            let first = b.file_first[fi];
            let top: Vec<(u32, &str)> = f
                .units
                .iter()
                .enumerate()
                .filter(|(_, u)| u.parent == Some(0))
                .take(12)
                .map(|(i, u)| (first + i as u32, u.qualname.as_str()))
                .collect();
            let line = if top.is_empty() {
                format!("{}\n", f.path)
            } else {
                format!(
                    "{}: {}\n",
                    f.path,
                    top.iter().map(|x| x.1).collect::<Vec<_>>().join(", ")
                )
            };
            let cost = estimate_tokens(&line);
            if used + cost > budget_tokens {
                truncated = true;
                break;
            }
            used += cost;
            text.push_str(&line);
            units.extend(top.iter().map(|x| b.unit_ids[x.0 as usize].clone()));
        }
        MapResult {
            engine_version: ENGINE_VERSION,
            index_hash: b.index_hash.clone(),
            tokens: estimate_tokens(&text),
            text,
            units,
            truncated,
        }
    }

    /// A ranked outline for `query`: files in rank order, each with its ranked units as
    /// `line: signature`, until `budget_tokens` is used.
    pub fn map(&self, query: &str, budget_tokens: usize) -> MapResult {
        let r = self.ranked(query);
        let mut by_file: Vec<(u32, Vec<u32>)> = Vec::new();
        let mut pos: HashMap<u32, usize> = HashMap::new();
        for &(g, _, _) in &r.units {
            let fi = self.built.units[g as usize].file;
            let i = *pos.entry(fi).or_insert_with(|| {
                by_file.push((fi, Vec::new()));
                by_file.len() - 1
            });
            by_file[i].1.push(g);
        }
        let mut text = String::new();
        let mut units = Vec::new();
        let mut used = 0usize;
        let mut truncated = false;
        'files: for (fi, gs) in &by_file {
            let header = format!("{}\n", self.files[*fi as usize].path);
            let mut header_written = false;
            for &g in gs {
                let u = self.unit(&self.built, g);
                let line = if u.kind == UnitKind::Module {
                    "  (module)\n".to_string()
                } else {
                    format!("  {}: {}\n", u.span.start_line, u.signature)
                };
                let cost = estimate_tokens(&line)
                    + if header_written {
                        0
                    } else {
                        estimate_tokens(&header)
                    };
                if used + cost > budget_tokens {
                    truncated = true;
                    break 'files;
                }
                if !header_written {
                    text.push_str(&header);
                    header_written = true;
                }
                text.push_str(&line);
                used += cost;
                units.push(self.built.unit_ids[g as usize].clone());
            }
        }
        MapResult {
            engine_version: ENGINE_VERSION,
            index_hash: self.built.index_hash.clone(),
            tokens: estimate_tokens(&text),
            text,
            units,
            truncated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_find_identifiers_paths_and_frames() {
        let (names, paths) = mentions("Calling `QuerySet.update()` in django.db.models fails; see bulk_update and HttpResponse.\n  File \"app/views.py\", line 3, in handle_request");
        for n in [
            "QuerySet",
            "update",
            "django",
            "models",
            "bulk_update",
            "HttpResponse",
            "handle_request",
        ] {
            assert!(names.contains(n), "{n} in {names:?}");
        }
        assert!(paths.contains("django.db.models"));
        assert!(paths.contains("app/views.py"));
    }

    #[test]
    fn demote_moves_tests_within_window_only() {
        let v: Vec<u32> = (0..60).collect();
        let d = demote(v, |x| x % 2 == 0);
        assert_eq!(&d[..3], &[1, 3, 5]);
        assert_eq!(d[25], 0);
        assert_eq!(&d[50..], &(50..60).collect::<Vec<_>>()[..]);
    }

    #[test]
    fn rrf_breaks_ties_by_key() {
        let a = [3u32, 1];
        let b = [1u32, 3];
        let r = rrf(&[&a, &b], |x| format!("k{x}"));
        assert_eq!(r.iter().map(|x| x.0).collect::<Vec<_>>(), vec![1, 3]);
    }
}
