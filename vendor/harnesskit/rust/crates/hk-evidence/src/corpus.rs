//! The corpus: documents, passages, the passage–entity graph, hybrid search, bridges and packs.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use hk_core::bm25::DynBm25;
use hk_core::entities;
use hk_core::ppr::WeightedCsr;
use hk_core::text::{for_each_prose_term, Interner};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::register::Register;

/// A passage is at most about this many words; longer paragraphs are split at sentence ends.
const PASSAGE_WORDS: usize = 120;
/// Reciprocal-rank fusion constant.
const RRF_K: f64 = 60.0;
/// Lexical candidates considered before fusion.
const LEXICAL_K: usize = 64;
/// PageRank restart: 0.5 as in HippoRAG; the walk stays close to the seeds.
const DAMPING: f64 = 0.5;
const EPSILON: f64 = 1e-5;
/// An entity in more than this share of passages (in a corpus of 10 or more) is too common to link.
const COMMON_SHARE: f64 = 0.3;

/// A document to add.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocInput {
    pub url: String,
    #[serde(default)]
    pub title: String,
    pub text: String,
    /// Source type (`primary`, `secondary`, …), kept and reported.
    #[serde(default)]
    pub kind: Option<String>,
}

/// A passage as returned to callers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Passage {
    /// `<url>#<ordinal>`: stable whatever order documents were added in.
    pub id: String,
    pub url: String,
    pub title: String,
    pub ord: u32,
    pub text: String,
    /// Byte offsets of the passage in its document's text.
    pub start: usize,
    pub end: usize,
    pub entities: Vec<String>,
    pub read: bool,
}

/// Where a hit ranked in each list that contributed to it (1-based).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HitRanks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub graph: Option<u32>,
}

/// A search or bridge result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Hit {
    pub id: String,
    pub url: String,
    pub title: String,
    pub ord: u32,
    pub text: String,
    pub score: f64,
    pub ranks: HitRanks,
    /// Entities shared with the seeds (bridges) or named by the passage (search), at most 8.
    pub entities: Vec<String>,
    pub read: bool,
}

/// A search.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchOptions {
    pub query: String,
    /// Entities carried from earlier hops (resolved answers); they seed the graph walk and join the lexical query.
    pub carry: Vec<String>,
    /// Passages (ids) or documents (urls) the walk starts from as well, e.g. what was read.
    pub seeds: Vec<String>,
    pub k: usize,
    /// Leave out passages already read.
    pub unread_only: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            query: String::new(),
            carry: Vec::new(),
            seeds: Vec::new(),
            k: 8,
            unread_only: false,
        }
    }
}

/// What the model should see now (see [`Corpus::pack`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pack {
    pub text: String,
    /// Approximate tokens (characters / 4).
    pub tokens: usize,
    /// Passages included as evidence (read) and as candidates (unread).
    pub evidence: Vec<String>,
    pub candidates: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CorpusStats {
    pub documents: usize,
    pub passages: usize,
    pub entities: usize,
    pub edges: usize,
    pub read: usize,
}

#[derive(Debug, Clone)]
struct Doc {
    url: String,
    title: String,
    passages: Vec<u32>,
}

#[derive(Debug, Clone)]
struct PassageRec {
    doc: u32,
    ord: u32,
    text: String,
    start: usize,
    end: usize,
    entities: Vec<u32>,
}

/// An in-memory corpus. See the crate docs.
#[derive(Debug, Default)]
pub struct Corpus {
    docs: Vec<Doc>,
    by_url: HashMap<String, u32>,
    passages: Vec<PassageRec>,
    by_id: HashMap<String, u32>,
    terms: Interner,
    bm25: DynBm25,
    ents: Interner,
    ent_passages: Vec<Vec<u32>>,
    read: BTreeSet<u32>,
    graph: WeightedCsr,
}

/// Split text into passages of at most about [`PASSAGE_WORDS`] words: paragraphs (blank lines),
/// then sentence groups. Returns byte ranges.
fn split(text: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut paras: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut j = i + 1;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'\r') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'\n' {
                paras.push((start, i));
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                start = j;
                i = j;
                continue;
            }
        }
        i += 1;
    }
    paras.push((start, text.len()));
    for (a, b) in paras {
        let para = &text[a..b];
        if para.trim().is_empty() {
            continue;
        }
        // Sentence ends: . ! ? followed by whitespace.
        let mut ends: Vec<usize> = Vec::new();
        let pb = para.as_bytes();
        for k in 0..pb.len() {
            if matches!(pb[k], b'.' | b'!' | b'?')
                && (k + 1 == pb.len() || pb[k + 1].is_ascii_whitespace())
            {
                ends.push(k + 1);
            }
        }
        if ends.last() != Some(&pb.len()) {
            ends.push(pb.len());
        }
        let mut s = 0;
        let mut words = 0;
        let mut last = 0;
        for e in ends {
            let w = para[last..e].split_whitespace().count();
            if words > 0 && words + w > PASSAGE_WORDS {
                out.push((a + s, a + last));
                s = last;
                words = 0;
            }
            words += w;
            last = e;
        }
        if last > s {
            out.push((a + s, a + last));
        }
    }
    out.into_iter()
        .map(|(x, y)| {
            let t = &text[x..y];
            let lead = t.len() - t.trim_start().len();
            let trail = t.len() - t.trim_end().len();
            (x + lead, y - trail)
        })
        .filter(|(x, y)| y > x)
        .collect()
}

/// The named parts of a compound name: "old city of jerusalem" also names "old city" and
/// "jerusalem", so a passage about the Old City of Jerusalem links to one about Jerusalem.
fn name_parts(name: &str) -> Vec<String> {
    const JOIN: &[&str] = &["of", "de", "la", "the", "and", "&", "in"];
    let words: Vec<&str> = name.split_whitespace().collect();
    if words.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    for w in words {
        if JOIN.contains(&w) {
            if !cur.is_empty() {
                out.push(cur.join(" "));
                cur.clear();
            }
        } else {
            cur.push(w);
        }
    }
    if !cur.is_empty() {
        out.push(cur.join(" "));
    }
    if out.len() < 2 {
        return Vec::new();
    }
    out.into_iter().filter(|p| p.len() >= 3).collect()
}

fn terms_of(text: &str) -> Vec<String> {
    let mut v = Vec::new();
    for_each_prose_term(text, |t| v.push(t.to_string()));
    v
}

impl Corpus {
    pub fn new() -> Corpus {
        Corpus::default()
    }

    /// Add documents. A URL already in the corpus is skipped (adding is idempotent). Returns
    /// (documents added, passages added).
    pub fn add(&mut self, docs: &[DocInput]) -> Result<(usize, usize)> {
        let mut added = (0, 0);
        for d in docs {
            if d.url.trim().is_empty() {
                return Err(Error::invalid("a document needs a url"));
            }
            if self.by_url.contains_key(&d.url) {
                continue;
            }
            let di = self.docs.len() as u32;
            let title = d.title.trim().to_string();
            let title_ent = entities::normalize(&title);
            let mut ids = Vec::new();
            for (ord, (a, b)) in split(&d.text).into_iter().enumerate() {
                let text = d.text[a..b].to_string();
                let pi = self.passages.len() as u32;
                // Index the title with every passage: a passage about "Notus, Idaho" rarely repeats it.
                let mut counts: BTreeMap<u32, u32> = BTreeMap::new();
                for t in terms_of(&format!("{title}\n{text}")) {
                    *counts.entry(self.terms.intern(&t)).or_insert(0) += 1;
                }
                let tc: Vec<(u32, u32)> = counts.into_iter().collect();
                self.bm25.add(pi, 0, &tc);
                let mut names: BTreeSet<String> = BTreeSet::new();
                for n in entities::extract(&text) {
                    names.extend(name_parts(&n));
                    names.insert(n);
                }
                if title_ent.len() >= 2 {
                    names.insert(title_ent.clone());
                }
                let ents: Vec<u32> = names
                    .iter()
                    .map(|n| {
                        let e = self.ents.intern(n);
                        if self.ent_passages.len() <= e as usize {
                            self.ent_passages.resize(e as usize + 1, Vec::new());
                        }
                        self.ent_passages[e as usize].push(pi);
                        e
                    })
                    .collect();
                let id = format!("{}#{}", d.url, ord);
                self.by_id.insert(id, pi);
                self.passages.push(PassageRec {
                    doc: di,
                    ord: ord as u32,
                    text,
                    start: a,
                    end: b,
                    entities: ents,
                });
                ids.push(pi);
            }
            self.by_url.insert(d.url.clone(), di);
            self.docs.push(Doc {
                url: d.url.clone(),
                title,
                passages: ids.clone(),
            });
            added.0 += 1;
            added.1 += ids.len();
        }
        if added.0 > 0 {
            self.rebuild_graph();
        }
        Ok(added)
    }

    /// Document frequency of an entity (passages naming it).
    fn ent_df(&self, e: u32) -> usize {
        self.ent_passages.get(e as usize).map_or(0, |v| v.len())
    }

    fn linkable(&self, e: u32) -> bool {
        let df = self.ent_df(e);
        let n = self.passages.len();
        df >= 2 && !(n >= 10 && df as f64 > COMMON_SHARE * n as f64)
    }

    /// Passage nodes are 0..P, entity nodes P..P+E. Passage–entity edges weigh 1/sqrt(df) both ways;
    /// neighbouring passages of one document are linked with weight 0.5.
    fn rebuild_graph(&mut self) {
        let p = self.passages.len();
        let n = p + self.ents.len();
        let mut edges = Vec::new();
        for (pi, rec) in self.passages.iter().enumerate() {
            for &e in &rec.entities {
                let df = self.ent_df(e).max(1) as f64;
                let w = 1.0 / df.sqrt();
                let en = (p + e as usize) as u32;
                edges.push((pi as u32, en, w));
                edges.push((en, pi as u32, w));
            }
        }
        for d in &self.docs {
            for w in d.passages.windows(2) {
                edges.push((w[0], w[1], 0.5));
                edges.push((w[1], w[0], 0.5));
            }
        }
        self.graph = WeightedCsr::build(n, edges);
    }

    fn passage_out(&self, pi: u32) -> Passage {
        let r = &self.passages[pi as usize];
        let d = &self.docs[r.doc as usize];
        Passage {
            id: format!("{}#{}", d.url, r.ord),
            url: d.url.clone(),
            title: d.title.clone(),
            ord: r.ord,
            text: r.text.clone(),
            start: r.start,
            end: r.end,
            entities: r
                .entities
                .iter()
                .map(|&e| self.ents.resolve(e).to_string())
                .collect(),
            read: self.read.contains(&pi),
        }
    }

    fn hit(&self, pi: u32, score: f64, ranks: HitRanks, entities: Vec<String>) -> Hit {
        let p = self.passage_out(pi);
        Hit {
            id: p.id,
            url: p.url,
            title: p.title,
            ord: p.ord,
            text: p.text,
            score,
            ranks,
            entities,
            read: p.read,
        }
    }

    /// Passage indexes named by `refs`: passage ids, or document urls (all of their passages).
    fn resolve_refs(&self, refs: &[String]) -> Result<Vec<u32>> {
        let mut out = Vec::new();
        for r in refs {
            if let Some(&p) = self.by_id.get(r) {
                out.push(p);
            } else if let Some(&d) = self.by_url.get(r) {
                out.extend(self.docs[d as usize].passages.iter().copied());
            } else {
                return Err(Error::UnknownPassage(r.clone()));
            }
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// A passage by id, if known.
    pub fn passage(&self, id: &str) -> Option<Passage> {
        self.by_id.get(id).map(|&p| self.passage_out(p))
    }

    /// Whether a passage id exists and has been read.
    pub fn is_read(&self, id: &str) -> Option<bool> {
        self.by_id.get(id).map(|p| self.read.contains(p))
    }

    /// Mark passages (ids) or whole documents (urls) as read and return them.
    pub fn read(&mut self, refs: &[String]) -> Result<Vec<Passage>> {
        let ps = self.resolve_refs(refs)?;
        for &p in &ps {
            self.read.insert(p);
        }
        Ok(ps.into_iter().map(|p| self.passage_out(p)).collect())
    }

    /// Hybrid multi-hop search (see the crate docs).
    pub fn search(&self, o: &SearchOptions) -> Result<Vec<Hit>> {
        let k = if o.k == 0 { 8 } else { o.k };
        let seeds = self.resolve_refs(&o.seeds)?;
        // Lexical: the query plus the carried entities.
        let text = std::iter::once(o.query.as_str())
            .chain(o.carry.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ");
        let mut q: Vec<(String, u32)> = terms_of(&text)
            .into_iter()
            .filter_map(|t| self.terms.get(&t).map(|id| (t, id)))
            .collect();
        q.sort();
        q.dedup();
        let lexical: Vec<u32> = self
            .bm25
            .search(&[], &q, LEXICAL_K, |_| true)
            .into_iter()
            .map(|(_, d)| d)
            .collect();
        // Graph: personalized PageRank from the query's and the carried entities, seeds and the top lexical hits.
        let p = self.passages.len();
        let mut walk: Vec<(u32, f64)> = Vec::new();
        let mut named: BTreeSet<u32> = BTreeSet::new();
        for g in entities::query_ngrams(&o.query) {
            if let Some(e) = self.ents.get(&g) {
                if self.ent_df(e) > 0 {
                    named.insert(e);
                }
            }
        }
        let mut carried: BTreeSet<u32> = BTreeSet::new();
        for c in &o.carry {
            if let Some(e) = self.ents.get(&entities::normalize(c)) {
                carried.insert(e);
            }
            for g in entities::query_ngrams(c) {
                if let Some(e) = self.ents.get(&g) {
                    carried.insert(e);
                }
            }
        }
        for &e in &named {
            walk.push(((p + e as usize) as u32, 1.0));
        }
        for &e in &carried {
            walk.push(((p + e as usize) as u32, 2.0));
        }
        for &s in &seeds {
            walk.push((s, 0.5));
        }
        for (r, &d) in lexical.iter().take(3).enumerate() {
            walk.push((d, 0.5 / (r as f64 + 1.0)));
        }
        let graph: Vec<u32> = if walk.is_empty() {
            Vec::new()
        } else {
            let score = self.graph.personalized_pagerank(&walk, DAMPING, EPSILON);
            let mut v: Vec<(f64, u32)> = (0..p as u32)
                .filter(|&i| score[i as usize] > 0.0)
                .map(|i| (score[i as usize], i))
                .collect();
            v.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            v.truncate(LEXICAL_K);
            v.into_iter().map(|(_, i)| i).collect()
        };
        let mut fused: BTreeMap<u32, (f64, HitRanks)> = BTreeMap::new();
        for (r, &d) in lexical.iter().enumerate() {
            let e = fused.entry(d).or_default();
            e.0 += 1.0 / (RRF_K + r as f64 + 1.0);
            e.1.lexical = Some(r as u32 + 1);
        }
        for (r, &d) in graph.iter().enumerate() {
            let e = fused.entry(d).or_default();
            e.0 += 1.0 / (RRF_K + r as f64 + 1.0);
            e.1.graph = Some(r as u32 + 1);
        }
        let mut hits: Vec<(f64, u32, HitRanks)> = fused
            .into_iter()
            .filter(|(d, _)| !(o.unread_only && self.read.contains(d)))
            .map(|(d, (s, r))| (s, d, r))
            .collect();
        hits.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| self.pid(a.1).cmp(&self.pid(b.1)))
        });
        hits.truncate(k);
        Ok(hits
            .into_iter()
            .map(|(s, d, r)| {
                let ents = self.passages[d as usize]
                    .entities
                    .iter()
                    .take(8)
                    .map(|&e| self.ents.resolve(e).to_string())
                    .collect();
                self.hit(d, round(s), r, ents)
            })
            .collect())
    }

    fn pid(&self, pi: u32) -> String {
        let r = &self.passages[pi as usize];
        format!("{}#{}", self.docs[r.doc as usize].url, r.ord)
    }

    /// Unread passages that share an entity with `from` (passage ids or urls), best first: the
    /// next hop, found from the evidence instead of the query. Each candidate scores the sum of
    /// 1/df over the shared entities (a rare shared name counts most); with a `focus` (the
    /// sub-question being worked on) that ranking is fused with the candidates' lexical relevance
    /// to it, so the bridge that also fits the question comes first.
    pub fn bridges(&self, from: &[String], focus: Option<&str>, k: usize) -> Result<Vec<Hit>> {
        let src = self.resolve_refs(from)?;
        let srcset: BTreeSet<u32> = src.iter().copied().collect();
        let mut score: BTreeMap<u32, (f64, BTreeSet<u32>)> = BTreeMap::new();
        for &s in &src {
            for &e in &self.passages[s as usize].entities {
                if !self.linkable(e) {
                    continue;
                }
                let w = 1.0 / self.ent_df(e) as f64;
                for &q in &self.ent_passages[e as usize] {
                    if srcset.contains(&q)
                        || self.read.contains(&q)
                        || self.passages[q as usize].doc == self.passages[s as usize].doc
                    {
                        continue;
                    }
                    let x = score.entry(q).or_default();
                    x.0 += w;
                    x.1.insert(e);
                }
            }
        }
        let mut v: Vec<(f64, u32, BTreeSet<u32>)> =
            score.into_iter().map(|(q, (s, es))| (s, q, es)).collect();
        v.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| self.pid(a.1).cmp(&self.pid(b.1)))
        });
        let mut ranks: Vec<HitRanks> = vec![HitRanks::default(); v.len()];
        if let Some(f) = focus.filter(|f| !f.trim().is_empty()) {
            let candidates: BTreeSet<u32> = v.iter().map(|x| x.1).collect();
            let mut q: Vec<(String, u32)> = terms_of(f)
                .into_iter()
                .filter_map(|t| self.terms.get(&t).map(|id| (t, id)))
                .collect();
            q.sort();
            q.dedup();
            let lexical: Vec<u32> = self
                .bm25
                .search(&[], &q, candidates.len().max(1), |d| {
                    candidates.contains(&d)
                })
                .into_iter()
                .map(|(_, d)| d)
                .collect();
            let mut fused: Vec<(f64, usize)> = v
                .iter()
                .enumerate()
                .map(|(i, x)| {
                    let lr = lexical.iter().position(|&d| d == x.1);
                    ranks[i] = HitRanks {
                        lexical: lr.map(|r| r as u32 + 1),
                        graph: Some(i as u32 + 1),
                    };
                    (
                        1.0 / (RRF_K + i as f64 + 1.0)
                            + lr.map_or(0.0, |r| 1.0 / (RRF_K + r as f64 + 1.0)),
                        i,
                    )
                })
                .collect();
            fused.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            let order: Vec<usize> = fused.iter().map(|x| x.1).collect();
            let scores: Vec<f64> = fused.iter().map(|x| x.0).collect();
            let old = std::mem::take(&mut v);
            let old_ranks = std::mem::take(&mut ranks);
            for (j, &i) in order.iter().enumerate() {
                v.push((scores[j], old[i].1, old[i].2.clone()));
                ranks.push(old_ranks[i].clone());
            }
        }
        let k = if k == 0 { 8 } else { k };
        Ok(v.into_iter()
            .zip(ranks)
            .take(k)
            .map(|((s, q, es), r)| {
                self.hit(
                    q,
                    round(s),
                    r,
                    es.into_iter()
                        .map(|e| self.ents.resolve(e).to_string())
                        .collect(),
                )
            })
            .collect())
    }

    /// The context for the register's active (or next) sub-question within `budget_tokens`:
    /// the register, the read evidence most relevant to it, then the best unread candidates.
    pub fn pack(&self, reg: &Register, budget_tokens: usize) -> Result<Pack> {
        let budget = budget_tokens.max(200) * 4;
        let next = reg.next();
        let mut text = String::new();
        text.push_str(&format!("Question: {}\n\nRequirements:\n", reg.question));
        for it in &reg.items {
            text.push_str(&it.line());
            text.push('\n');
        }
        let mut evidence = Vec::new();
        let mut candidates = Vec::new();
        if let Some(item) = &next.item {
            let focus = SearchOptions {
                query: next.query.clone(),
                carry: next.carry.clone(),
                seeds: Vec::new(),
                k: 32,
                unread_only: false,
            };
            let hits = self.search(&focus)?;
            let header = format!("\nEvidence for {} (read):\n", item.id);
            let mut sec = String::new();
            for h in hits.iter().filter(|h| h.read) {
                let line = format!("[{}] {}: {}\n", h.id, h.title, h.text);
                if text.len() + header.len() + sec.len() + line.len() > budget * 2 / 3 {
                    break;
                }
                sec.push_str(&line);
                evidence.push(h.id.clone());
            }
            if !sec.is_empty() {
                text.push_str(&header);
                text.push_str(&sec);
            }
            let header = format!("\nUnread candidates for {}:\n", item.id);
            let mut sec = String::new();
            for h in hits.iter().filter(|h| !h.read).take(6) {
                let snippet: String = h.text.chars().take(200).collect();
                let line = format!("[{}] {}: {}\n", h.id, h.title, snippet);
                if text.len() + header.len() + sec.len() + line.len() > budget {
                    break;
                }
                sec.push_str(&line);
                candidates.push(h.id.clone());
            }
            if !sec.is_empty() {
                text.push_str(&header);
                text.push_str(&sec);
            }
        } else {
            text.push_str(&format!("\n{}\n", next.status_line()));
        }
        let tokens = text.len().div_ceil(4);
        Ok(Pack {
            text,
            tokens,
            evidence,
            candidates,
        })
    }

    pub fn stats(&self) -> CorpusStats {
        CorpusStats {
            documents: self.docs.len(),
            passages: self.passages.len(),
            entities: self.ents.len(),
            edges: self.graph.edge_count(),
            read: self.read.len(),
        }
    }
}

fn round(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compound_names_name_their_parts() {
        assert_eq!(
            name_parts("old city of jerusalem"),
            vec!["old city", "jerusalem"]
        );
        assert!(name_parts("al-aqsa mosque").is_empty());
        assert!(name_parts("bank of england").contains(&"england".to_string()));
    }

    #[test]
    fn split_keeps_paragraphs_and_caps_length() {
        let long = (0..60)
            .map(|i| format!("Sentence number {i} ends here."))
            .collect::<Vec<_>>()
            .join(" ");
        let text = format!("First paragraph. Short.\n\n{long}\n  \nLast one");
        let parts = split(&text);
        assert_eq!(&text[parts[0].0..parts[0].1], "First paragraph. Short.");
        assert!(parts.len() >= 4, "{parts:?}");
        for &(a, b) in &parts[1..parts.len() - 1] {
            assert!(text[a..b].split_whitespace().count() <= PASSAGE_WORDS);
        }
        assert_eq!(
            &text[parts.last().unwrap().0..parts.last().unwrap().1],
            "Last one"
        );
    }
}
