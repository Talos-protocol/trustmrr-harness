//! BM25 (Okapi, k1 = 1.2, b = 0.75) over interned terms: [`Bm25`], built once from a fixed set
//! of documents, and [`DynBm25`], which takes appends and deletes and can be split into
//! partitions that are searched together.
//!
//! Determinism: query terms are scored in the order of their strings (not their ids), each
//! document's score is accumulated in that order in `f64`, and ties are broken by document index,
//! which the engine assigns in path order. Two indexes built from the same documents therefore
//! rank identically even if their interners assigned different ids.

/// A document: its terms with counts.
pub type TermCounts = [(u32, u32)];

/// A static BM25 index.
#[derive(Debug, Default)]
pub struct Bm25 {
    /// Postings by term id: (document, term frequency), in document order.
    postings: Vec<Vec<(u32, f32)>>,
    doc_len: Vec<f32>,
    avg_len: f64,
}

const K1: f64 = 1.2;
const B: f64 = 0.75;

impl Bm25 {
    /// Build from documents in index order. `vocab` is the number of term ids in use.
    pub fn build<'a>(docs: impl Iterator<Item = &'a TermCounts>, vocab: usize) -> Bm25 {
        let mut postings: Vec<Vec<(u32, f32)>> = vec![Vec::new(); vocab];
        let mut doc_len = Vec::new();
        for (d, terms) in docs.enumerate() {
            let mut len = 0u64;
            for &(t, c) in terms {
                postings[t as usize].push((d as u32, c as f32));
                len += u64::from(c);
            }
            doc_len.push(len as f32);
        }
        let avg_len = if doc_len.is_empty() {
            0.0
        } else {
            doc_len.iter().map(|&l| f64::from(l)).sum::<f64>() / doc_len.len() as f64
        };
        Bm25 {
            postings,
            doc_len,
            avg_len,
        }
    }

    /// Number of documents.
    pub fn len(&self) -> usize {
        self.doc_len.len()
    }

    /// True when the index has no documents.
    pub fn is_empty(&self) -> bool {
        self.doc_len.is_empty()
    }

    /// Score documents for `query` and return the best `k` as (score, doc), best first.
    /// `query` holds (term string, term id) pairs; duplicates are ignored.
    pub fn search(&self, query: &[(String, u32)], k: usize) -> Vec<(f64, u32)> {
        let n = self.len();
        if n == 0 || k == 0 {
            return Vec::new();
        }
        let mut q: Vec<&(String, u32)> = query.iter().collect();
        q.sort_by(|a, b| a.0.cmp(&b.0));
        q.dedup_by(|a, b| a.0 == b.0);
        let mut score = vec![0f64; n];
        let mut touched: Vec<u32> = Vec::new();
        for (_, t) in q {
            let Some(p) = self.postings.get(*t as usize) else {
                continue;
            };
            if p.is_empty() {
                continue;
            }
            let df = p.len() as f64;
            let idf = (1.0 + (n as f64 - df + 0.5) / (df + 0.5)).ln();
            for &(d, tf) in p {
                let tf = f64::from(tf);
                let len = f64::from(self.doc_len[d as usize]);
                let norm = if self.avg_len > 0.0 {
                    1.0 - B + B * len / self.avg_len
                } else {
                    1.0
                };
                if score[d as usize] == 0.0 {
                    touched.push(d);
                }
                score[d as usize] += idf * tf * (K1 + 1.0) / (tf + K1 * norm);
            }
        }
        let mut hits: Vec<(f64, u32)> = touched
            .into_iter()
            .map(|d| (score[d as usize], d))
            .filter(|(s, _)| *s > 0.0)
            .collect();
        let cmp = |a: &(f64, u32), b: &(f64, u32)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
        if hits.len() > k {
            hits.select_nth_unstable_by(k - 1, cmp);
            hits.truncate(k);
        }
        hits.sort_by(cmp);
        hits
    }
}

/// One partition of a [`DynBm25`]: its own postings and live statistics.
#[derive(Debug, Default, Clone)]
struct Partition {
    /// Postings by term id: (document, term frequency), in insertion order.
    postings: Vec<Vec<(u32, f32)>>,
    /// Live documents containing each term.
    df: Vec<u32>,
    live_docs: u64,
    live_len: f64,
}

/// An incremental BM25 index: documents are added and removed one at a time, and each document
/// belongs to one partition (a scope, a tenant, a corpus). A search names the partitions it covers
/// and is scored with the statistics of exactly those partitions (document count, average length,
/// document frequency), so a partition searched alone ranks as if it were its own index.
///
/// Determinism: as for [`Bm25`], query terms are scored in string order, partitions in id order
/// and postings in insertion order, so every document's score is summed in a fixed order; ties are
/// broken by document id.
#[derive(Debug, Default, Clone)]
pub struct DynBm25 {
    parts: Vec<Partition>,
    doc_part: Vec<u32>,
    doc_len: Vec<f32>,
    doc_terms: Vec<Box<[(u32, u32)]>>,
    live: Vec<bool>,
    dead_postings: usize,
    total_postings: usize,
}

const NO_PART: u32 = u32::MAX;

impl DynBm25 {
    /// An empty index.
    pub fn new() -> DynBm25 {
        DynBm25::default()
    }

    /// Add document `doc` to partition `part` with its (term id, count) pairs. A document that
    /// is already live is replaced.
    pub fn add(&mut self, doc: u32, part: u32, terms: &[(u32, u32)]) {
        let d = doc as usize;
        if d < self.live.len() && self.live[d] {
            self.remove(doc);
        }
        if self.live.len() <= d {
            self.live.resize(d + 1, false);
            self.doc_part.resize(d + 1, NO_PART);
            self.doc_len.resize(d + 1, 0.0);
            self.doc_terms.resize(d + 1, Box::default());
        }
        let p = part as usize;
        if self.parts.len() <= p {
            self.parts.resize(p + 1, Partition::default());
        }
        let mut sorted: Vec<(u32, u32)> = terms.iter().copied().filter(|t| t.1 > 0).collect();
        sorted.sort_unstable();
        sorted.dedup_by(|a, b| {
            if a.0 == b.0 {
                b.1 += a.1;
                true
            } else {
                false
            }
        });
        let part = &mut self.parts[p];
        let mut len = 0u64;
        for &(t, c) in &sorted {
            let ti = t as usize;
            if part.postings.len() <= ti {
                part.postings.resize(ti + 1, Vec::new());
                part.df.resize(ti + 1, 0);
            }
            part.postings[ti].push((doc, c as f32));
            part.df[ti] += 1;
            len += u64::from(c);
        }
        part.live_docs += 1;
        part.live_len += len as f64;
        self.total_postings += sorted.len();
        self.live[d] = true;
        self.doc_part[d] = p as u32;
        self.doc_len[d] = len as f32;
        self.doc_terms[d] = sorted.into_boxed_slice();
    }

    /// Remove document `doc` (no-op when it is not live). Its postings are skipped from now on
    /// and dropped by the next [`DynBm25::compact`].
    pub fn remove(&mut self, doc: u32) {
        let d = doc as usize;
        if d >= self.live.len() || !self.live[d] {
            return;
        }
        let part = &mut self.parts[self.doc_part[d] as usize];
        for &(t, _) in self.doc_terms[d].iter() {
            part.df[t as usize] -= 1;
        }
        part.live_docs -= 1;
        part.live_len -= f64::from(self.doc_len[d]);
        self.dead_postings += self.doc_terms[d].len();
        self.live[d] = false;
        self.doc_terms[d] = Box::default();
    }

    /// True when `doc` is live.
    pub fn contains(&self, doc: u32) -> bool {
        self.live.get(doc as usize).copied().unwrap_or(false)
    }

    /// Live documents of `parts` (all partitions when empty) containing term `term`.
    pub fn df(&self, parts: &[u32], term: u32) -> u64 {
        let t = term as usize;
        let count = |p: &Partition| u64::from(p.df.get(t).copied().unwrap_or(0));
        if parts.is_empty() {
            self.parts.iter().map(count).sum()
        } else {
            parts
                .iter()
                .filter_map(|&p| self.parts.get(p as usize))
                .map(count)
                .sum()
        }
    }

    /// Live documents across all partitions.
    pub fn live_docs(&self) -> u64 {
        self.parts.iter().map(|p| p.live_docs).sum()
    }

    /// Share of postings that belong to removed documents.
    pub fn garbage_ratio(&self) -> f64 {
        if self.total_postings == 0 {
            0.0
        } else {
            self.dead_postings as f64 / self.total_postings as f64
        }
    }

    /// Drop the postings of removed documents.
    pub fn compact(&mut self) {
        if self.dead_postings == 0 {
            return;
        }
        let live = &self.live;
        for part in &mut self.parts {
            for list in &mut part.postings {
                list.retain(|&(d, _)| live[d as usize]);
            }
        }
        self.total_postings -= self.dead_postings;
        self.dead_postings = 0;
    }

    /// Score live documents of `parts` (all partitions when empty) for `query` and return the
    /// best `k` as (score, doc), best first. `accept` filters documents before scoring; it does not
    /// change the statistics. `query` holds (term string, term id) pairs; duplicates are ignored.
    pub fn search(
        &self,
        parts: &[u32],
        query: &[(String, u32)],
        k: usize,
        accept: impl Fn(u32) -> bool,
    ) -> Vec<(f64, u32)> {
        if k == 0 {
            return Vec::new();
        }
        let mut ids: Vec<usize> = if parts.is_empty() {
            (0..self.parts.len()).collect()
        } else {
            parts
                .iter()
                .map(|&p| p as usize)
                .filter(|&p| p < self.parts.len())
                .collect()
        };
        ids.sort_unstable();
        ids.dedup();
        let n: u64 = ids.iter().map(|&p| self.parts[p].live_docs).sum();
        if n == 0 {
            return Vec::new();
        }
        let avg = ids.iter().map(|&p| self.parts[p].live_len).sum::<f64>() / n as f64;
        let mut q: Vec<&(String, u32)> = query.iter().collect();
        q.sort_by(|a, b| a.0.cmp(&b.0));
        q.dedup_by(|a, b| a.0 == b.0);
        let mut score: std::collections::HashMap<u32, f64> = std::collections::HashMap::new();
        let mut accepted: std::collections::HashMap<u32, bool> = std::collections::HashMap::new();
        for (_, t) in q {
            let ti = *t as usize;
            let df: u64 = ids
                .iter()
                .map(|&p| u64::from(self.parts[p].df.get(ti).copied().unwrap_or(0)))
                .sum();
            if df == 0 {
                continue;
            }
            let idf = (1.0 + (n as f64 - df as f64 + 0.5) / (df as f64 + 0.5)).ln();
            for &p in &ids {
                let Some(list) = self.parts[p].postings.get(ti) else {
                    continue;
                };
                for &(d, tf) in list {
                    if !self.live[d as usize] {
                        continue;
                    }
                    if !*accepted.entry(d).or_insert_with(|| accept(d)) {
                        continue;
                    }
                    let tf = f64::from(tf);
                    let len = f64::from(self.doc_len[d as usize]);
                    let norm = if avg > 0.0 {
                        1.0 - B + B * len / avg
                    } else {
                        1.0
                    };
                    *score.entry(d).or_insert(0.0) += idf * tf * (K1 + 1.0) / (tf + K1 * norm);
                }
            }
        }
        let mut hits: Vec<(f64, u32)> = score
            .into_iter()
            .filter(|(_, s)| *s > 0.0)
            .map(|(d, s)| (s, d))
            .collect();
        let cmp = |a: &(f64, u32), b: &(f64, u32)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
        if hits.len() > k {
            hits.select_nth_unstable_by(k - 1, cmp);
            hits.truncate(k);
        }
        hits.sort_by(cmp);
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(terms: &[(&str, u32)]) -> Vec<(String, u32)> {
        terms.iter().map(|(s, i)| (s.to_string(), *i)).collect()
    }

    #[test]
    fn ranks_rare_terms_higher_and_breaks_ties_by_doc() {
        // term 0 = "common" (in every doc), term 1 = "rare" (doc 2 only)
        let docs: Vec<Vec<(u32, u32)>> = vec![
            vec![(0, 1)],
            vec![(0, 1)],
            vec![(0, 1), (1, 1)],
            vec![(0, 1)],
        ];
        let idx = Bm25::build(docs.iter().map(|d| d.as_slice()), 2);
        let hits = idx.search(&q(&[("rare", 1), ("common", 0)]), 10);
        assert_eq!(hits[0].1, 2);
        let rest: Vec<u32> = hits[1..].iter().map(|h| h.1).collect();
        assert_eq!(rest, vec![0, 1, 3], "equal scores keep document order");
        assert_eq!(idx.search(&q(&[("common", 0)]), 2).len(), 2);
    }

    #[test]
    fn result_does_not_depend_on_term_ids_or_query_order() {
        let a: Vec<Vec<(u32, u32)>> = vec![vec![(0, 2), (1, 1)], vec![(1, 3)]];
        let b: Vec<Vec<(u32, u32)>> = vec![vec![(1, 2), (0, 1)], vec![(0, 3)]]; // same docs, ids swapped
        let ia = Bm25::build(a.iter().map(|d| d.as_slice()), 2);
        let ib = Bm25::build(b.iter().map(|d| d.as_slice()), 2);
        let ra = ia.search(&q(&[("x", 0), ("y", 1)]), 5);
        let rb = ib.search(&q(&[("y", 0), ("x", 1)]), 5);
        assert_eq!(ra, rb);
    }

    #[test]
    fn empty_index_and_unknown_terms() {
        let idx = Bm25::build(std::iter::empty(), 0);
        assert!(idx.search(&q(&[("x", 0)]), 5).is_empty());
        let docs: Vec<Vec<(u32, u32)>> = vec![vec![(0, 1)]];
        let idx = Bm25::build(docs.iter().map(|d| d.as_slice()), 1);
        assert!(idx.search(&q(&[("nope", 7)]), 5).is_empty());
    }

    #[test]
    fn dynamic_matches_static_on_one_partition() {
        let docs: Vec<Vec<(u32, u32)>> = vec![
            vec![(0, 1), (2, 3)],
            vec![(0, 2)],
            vec![(0, 1), (1, 1)],
            vec![(1, 4), (2, 1)],
        ];
        let st = Bm25::build(docs.iter().map(|d| d.as_slice()), 3);
        let mut dy = DynBm25::new();
        for (i, d) in docs.iter().enumerate() {
            dy.add(i as u32, 0, d);
        }
        let query = q(&[("a", 0), ("b", 1), ("c", 2)]);
        assert_eq!(st.search(&query, 10), dy.search(&[], &query, 10, |_| true));
    }

    #[test]
    fn dynamic_remove_replace_partition_and_filter() {
        let mut dy = DynBm25::new();
        dy.add(0, 0, &[(0, 1)]);
        dy.add(1, 0, &[(0, 1), (1, 1)]);
        dy.add(2, 1, &[(1, 2)]);
        dy.add(5, 1, &[(0, 1)]);
        let query = q(&[("x", 0), ("y", 1)]);
        let all: Vec<u32> = dy
            .search(&[], &query, 10, |_| true)
            .iter()
            .map(|h| h.1)
            .collect();
        assert_eq!(all.len(), 4);
        let p1: Vec<u32> = dy
            .search(&[1], &query, 10, |_| true)
            .iter()
            .map(|h| h.1)
            .collect();
        assert_eq!(p1, vec![2, 5]);
        assert!(dy
            .search(&[0], &query, 10, |d| d != 1)
            .iter()
            .all(|h| h.1 == 0));
        dy.remove(1);
        assert!(!dy.contains(1));
        assert_eq!(dy.live_docs(), 3);
        assert!(dy.garbage_ratio() > 0.0);
        let after: Vec<u32> = dy
            .search(&[0], &query, 10, |_| true)
            .iter()
            .map(|h| h.1)
            .collect();
        assert_eq!(after, vec![0]);
        dy.compact();
        assert_eq!(dy.garbage_ratio(), 0.0);
        assert_eq!(dy.search(&[0], &query, 10, |_| true).len(), 1);
        // Re-adding a live id replaces it.
        dy.add(0, 0, &[(1, 1)]);
        assert_eq!(dy.live_docs(), 3);
        assert_eq!(dy.search(&[0], &q(&[("x", 0)]), 10, |_| true).len(), 0);
        assert!(dy.search(&[7], &query, 10, |_| true).is_empty());
    }
}
