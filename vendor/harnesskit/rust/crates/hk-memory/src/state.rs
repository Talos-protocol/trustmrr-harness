//! The folded state of the log, and the indexes kept in step with it.
//!
//! State is a pure fold of records: the same log gives the same items, the same indexes and the
//! same chain hash on every machine. Indexes are maintained incrementally as records apply, and
//! rebuilt from the items when a store is opened.

use crate::model::{Item, Op, Record, Status};
use hk_core::bm25::DynBm25;
use hk_core::ppr::WeightedCsr;
use hk_core::text::{for_each_prose_term, Interner};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

/// Entities linked to more live items than this carry too little signal to connect them.
const MAX_ENTITY_DEGREE: usize = 400;

/// The item graph used for ranking: items, plus one node per (scope, entity), (scope, session),
/// code unit and file, with edges between an item and what it mentions or belongs to, and
/// between an item and the one that superseded it.
#[derive(Debug, Default)]
pub(crate) struct ItemGraph {
    pub csr: WeightedCsr,
    pub entity_node: HashMap<(u32, String), u32>,
    pub unit_node: HashMap<String, u32>,
    pub path_node: HashMap<String, u32>,
}

/// Items and indexes.
#[derive(Default)]
pub(crate) struct State {
    pub items: Vec<Item>,
    pub by_id: HashMap<String, u32>,
    pub seq: u64,
    pub head: String,
    /// Bumped by every applied record; keys the read cache.
    pub version: u64,
    pub terms: Interner,
    pub bm25: DynBm25,
    pub scopes: Interner,
    pub content: HashMap<String, u32>,
    pub slots: HashMap<(String, String), Vec<u32>>,
    pub entities: HashMap<(u32, String), Vec<u32>>,
    pub sessions: HashMap<(u32, String), Vec<u32>>,
    /// Each session as one document (the sum of its items' terms), for ranking conversations
    /// and runs as wholes.
    pub session_bm25: DynBm25,
    pub session_docs: HashMap<(u32, String), u32>,
    pub session_keys: Vec<(u32, String)>,
    session_terms: Vec<BTreeMap<u32, u32>>,
    pub anchor_units: HashMap<String, Vec<u32>>,
    pub anchor_paths: HashMap<String, Vec<u32>>,
    graph: Mutex<Option<Arc<ItemGraph>>>,
}

fn push_unique(v: &mut Vec<u32>, x: u32) {
    if !v.contains(&x) {
        v.push(x);
    }
}

impl State {
    /// The chain hash after `record`, given the hash before it.
    pub(crate) fn chain(prev: &str, record: &Record) -> String {
        let mut bytes = prev.as_bytes().to_vec();
        bytes.extend(bincode::serialize(record).expect("records serialize"));
        hk_core::short_hash(&bytes, 8)
    }

    /// Rebuild state from a base (items folded up to `seq`, chain hash `head`).
    pub(crate) fn from_items(items: Vec<Item>, seq: u64, head: String) -> State {
        let mut s = State {
            seq,
            head,
            ..State::default()
        };
        for item in items {
            let i = s.items.len() as u32;
            s.by_id.insert(item.id.clone(), i);
            s.items.push(item);
            s.index(i);
        }
        s
    }

    /// Item index for an id.
    pub(crate) fn get(&self, id: &str) -> Option<u32> {
        self.by_id.get(id).copied()
    }

    /// The (term string, id) pairs of a query, for BM25.
    pub(crate) fn query_terms(&self, query: &str) -> Vec<(String, u32)> {
        let mut out: Vec<(String, u32)> = Vec::new();
        for_each_prose_term(query, |t| {
            if let Some(id) = self.terms.get(t) {
                if !out.iter().any(|(s, _)| s == t) {
                    out.push((t.to_string(), id));
                }
            }
        });
        out
    }

    fn doc_terms(&mut self, i: u32) -> Vec<(u32, u32)> {
        let it = &self.items[i as usize];
        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        let add = |text: &str, w: u32, counts: &mut BTreeMap<String, u32>| {
            for_each_prose_term(text, |t| *counts.entry(t.to_string()).or_insert(0) += w);
        };
        if let Some(t) = &it.title {
            add(t, 2, &mut counts);
        }
        if let Some(k) = &it.key {
            add(k, 1, &mut counts);
        }
        for t in &it.tags {
            add(t, 1, &mut counts);
        }
        for e in &it.entities {
            add(e, 1, &mut counts);
        }
        add(&it.text, 2, &mut counts);
        if let Some(d) = &it.detail {
            add(d, 1, &mut counts);
        }
        counts
            .into_iter()
            .map(|(t, c)| (self.terms.intern(&t), c))
            .collect()
    }

    /// Add item `i` to every index (no-op for forgotten items).
    fn index(&mut self, i: u32) {
        if self.items[i as usize].status() == Status::Forgotten {
            return;
        }
        let terms = self.doc_terms(i);
        let scope = self.scopes.intern(&self.items[i as usize].scope);
        if let Some(sess) = self.items[i as usize].session.clone() {
            self.session_terms_update(scope, sess, &terms, true);
        }
        let it = &self.items[i as usize];
        self.bm25.add(i, scope, &terms);
        self.content.insert(it.content_hash.clone(), i);
        if let Some(k) = &it.key {
            push_unique(
                self.slots.entry((it.scope.clone(), k.clone())).or_default(),
                i,
            );
        }
        for e in &it.entities {
            push_unique(self.entities.entry((scope, e.clone())).or_default(), i);
        }
        if let Some(sess) = &it.session {
            push_unique(self.sessions.entry((scope, sess.clone())).or_default(), i);
        }
        for a in &it.anchors {
            if let Some(u) = &a.unit {
                push_unique(self.anchor_units.entry(u.clone()).or_default(), i);
            }
            push_unique(self.anchor_paths.entry(a.path.clone()).or_default(), i);
        }
    }

    /// Add (or subtract) an item's terms to its session's document and re-index the session.
    fn session_terms_update(
        &mut self,
        scope: u32,
        session: String,
        terms: &[(u32, u32)],
        add: bool,
    ) {
        let key = (scope, session);
        let d = match self.session_docs.get(&key) {
            Some(&d) => d,
            None if add => {
                let d = self.session_keys.len() as u32;
                self.session_docs.insert(key.clone(), d);
                self.session_keys.push(key);
                self.session_terms.push(BTreeMap::new());
                d
            }
            None => return,
        };
        let counts = &mut self.session_terms[d as usize];
        for &(t, c) in terms {
            if add {
                *counts.entry(t).or_insert(0) += c;
            } else if let Some(x) = counts.get_mut(&t) {
                *x = x.saturating_sub(c);
                if *x == 0 {
                    counts.remove(&t);
                }
            }
        }
        if counts.is_empty() {
            self.session_bm25.remove(d);
        } else {
            let v: Vec<(u32, u32)> = counts.iter().map(|(&t, &c)| (t, c)).collect();
            self.session_bm25.add(d, scope, &v);
        }
        if self.session_bm25.garbage_ratio() > 0.5 {
            self.session_bm25.compact();
        }
    }

    /// Remove item `i` from every index.
    fn unindex(&mut self, i: u32) {
        if self.bm25.contains(i) {
            if let (Some(sess), Some(scope)) = (
                self.items[i as usize].session.clone(),
                self.scopes.get(&self.items[i as usize].scope),
            ) {
                let terms = self.doc_terms(i);
                self.session_terms_update(scope, sess, &terms, false);
            }
        }
        let it = &self.items[i as usize];
        self.bm25.remove(i);
        if self.content.get(&it.content_hash) == Some(&i) {
            self.content.remove(&it.content_hash);
        }
        let Some(scope) = self.scopes.get(&it.scope) else {
            return;
        };
        let drop = |v: &mut Vec<u32>| v.retain(|&x| x != i);
        if let Some(k) = &it.key {
            if let Some(v) = self.slots.get_mut(&(it.scope.clone(), k.clone())) {
                drop(v);
            }
        }
        for e in &it.entities {
            if let Some(v) = self.entities.get_mut(&(scope, e.clone())) {
                drop(v);
            }
        }
        if let Some(sess) = &it.session {
            if let Some(v) = self.sessions.get_mut(&(scope, sess.clone())) {
                drop(v);
            }
        }
        for a in &it.anchors {
            if let Some(u) = &a.unit {
                if let Some(v) = self.anchor_units.get_mut(u) {
                    drop(v);
                }
            }
            if let Some(v) = self.anchor_paths.get_mut(&a.path) {
                drop(v);
            }
        }
    }

    fn item_mut(&mut self, id: &str) -> Result<u32, String> {
        self.by_id
            .get(id)
            .copied()
            .ok_or_else(|| format!("unknown item {id}"))
    }

    /// Apply one record. Records must arrive in sequence.
    pub(crate) fn apply(&mut self, r: &Record) -> Result<(), String> {
        if r.seq != self.seq + 1 {
            return Err(format!(
                "record {} out of sequence (state is at {})",
                r.seq, self.seq
            ));
        }
        match &r.op {
            Op::Put(item) => {
                if self.by_id.contains_key(&item.id) {
                    return Err(format!("item {} already exists", item.id));
                }
                let i = self.items.len() as u32;
                self.by_id.insert(item.id.clone(), i);
                self.items.push((**item).clone());
                self.index(i);
            }
            Op::Merge { id, provenance } => {
                let i = self.item_mut(id)? as usize;
                let it = &mut self.items[i];
                if !it
                    .provenance
                    .iter()
                    .any(|p| p.run_id == provenance.run_id && p.source == provenance.source)
                {
                    it.provenance.push(provenance.clone());
                }
            }
            Op::Supersede { old, by } => {
                self.item_mut(by)?;
                let i = self.item_mut(old)? as usize;
                self.items[i].superseded = Some((r.seq, by.clone()));
            }
            Op::Status { id, status, reason } => {
                if *status == Status::Forgotten {
                    return Err("use forget to delete an item".into());
                }
                let i = self.item_mut(id)? as usize;
                self.items[i]
                    .status_log
                    .push((r.seq, *status, reason.clone()));
            }
            Op::Feedback { id, helpful, .. } => {
                let i = self.item_mut(id)? as usize;
                self.items[i].feedback.push((r.seq, *helpful));
            }
            Op::Forget { id, reason } => {
                let i = self.item_mut(id)?;
                self.unindex(i);
                let it = &mut self.items[i as usize];
                it.text.clear();
                it.title = None;
                it.detail = None;
                it.key = None;
                it.entities.clear();
                it.tags.clear();
                it.anchors.clear();
                it.flags.clear();
                for p in &mut it.provenance {
                    p.evidence.clear();
                }
                it.status_log
                    .push((r.seq, Status::Forgotten, reason.clone()));
            }
            Op::Reanchor { id, anchors } => {
                let i = self.item_mut(id)?;
                self.unindex(i);
                self.items[i as usize].anchors = anchors.clone();
                self.index(i);
            }
        }
        self.head = State::chain(&self.head, r);
        self.seq = r.seq;
        self.version += 1;
        *self.graph.lock().unwrap_or_else(|p| p.into_inner()) = None;
        Ok(())
    }

    /// The ranking graph, built on first use after a change.
    pub(crate) fn graph(&self) -> Arc<ItemGraph> {
        let mut g = self.graph.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(g) = g.as_ref() {
            return g.clone();
        }
        let built = Arc::new(self.build_graph());
        *g = Some(built.clone());
        built
    }

    fn build_graph(&self) -> ItemGraph {
        let n = self.items.len() as u32;
        let mut next = n;
        let mut g = ItemGraph::default();
        let mut edges: Vec<(u32, u32, f64)> = Vec::new();
        let link = |a: u32, b: u32, w: f64, edges: &mut Vec<(u32, u32, f64)>| {
            edges.push((a, b, w));
            edges.push((b, a, w));
        };
        let live = |i: &u32| self.bm25.contains(*i);
        // Sorted keys so node numbering, and therefore every sum, is the same on every run.
        let mut ents: Vec<(&(u32, String), &Vec<u32>)> = self.entities.iter().collect();
        ents.sort_by(|a, b| a.0.cmp(b.0));
        for (key, items) in ents {
            let members: Vec<u32> = items.iter().copied().filter(live).collect();
            if members.is_empty() || members.len() > MAX_ENTITY_DEGREE {
                continue;
            }
            let node = next;
            next += 1;
            g.entity_node.insert(key.clone(), node);
            for i in members {
                link(i, node, 1.0, &mut edges);
            }
        }
        let mut sess: Vec<(&(u32, String), &Vec<u32>)> = self.sessions.iter().collect();
        sess.sort_by(|a, b| a.0.cmp(b.0));
        for (_, items) in sess {
            let members: Vec<u32> = items.iter().copied().filter(live).collect();
            if members.len() < 2 {
                continue;
            }
            let node = next;
            next += 1;
            for i in members {
                link(i, node, 0.5, &mut edges);
            }
        }
        let mut units: Vec<(&String, &Vec<u32>)> = self.anchor_units.iter().collect();
        units.sort_by(|a, b| a.0.cmp(b.0));
        for (u, items) in units {
            let members: Vec<u32> = items.iter().copied().filter(live).collect();
            if members.is_empty() {
                continue;
            }
            let node = next;
            next += 1;
            g.unit_node.insert(u.clone(), node);
            for i in members {
                link(i, node, 1.0, &mut edges);
            }
        }
        let mut paths: Vec<(&String, &Vec<u32>)> = self.anchor_paths.iter().collect();
        paths.sort_by(|a, b| a.0.cmp(b.0));
        for (p, items) in paths {
            let members: Vec<u32> = items.iter().copied().filter(live).collect();
            if members.is_empty() {
                continue;
            }
            let node = next;
            next += 1;
            g.path_node.insert(p.clone(), node);
            for i in members {
                link(i, node, 0.5, &mut edges);
            }
        }
        for (i, it) in self.items.iter().enumerate() {
            if let Some((_, by)) = &it.superseded {
                if let Some(&j) = self.by_id.get(by) {
                    if live(&(i as u32)) && live(&j) {
                        link(i as u32, j, 0.5, &mut edges);
                    }
                }
            }
        }
        g.csr = WeightedCsr::build(next as usize, edges);
        g
    }
}
