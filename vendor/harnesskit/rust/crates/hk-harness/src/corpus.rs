//! The corpus environment: a set of documents to answer from, over the evidence engine.
//!
//! Passages get short names (`P1`, `P2`, …) so a model can cite and follow them without
//! copying URLs. Search returns whole passages, not snippets: what decides a multi-hop
//! answer is whether every supporting passage was actually read.

use hk_evidence::{Corpus, DocInput, SearchOptions};
use hk_kernel::tool::{Environment, ToolDef, ToolOutput, ToolSet};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

pub struct PassageRef {
    pub alias: String,
    pub id: String,
    pub title: String,
    pub text: String,
}

pub struct CorpusState {
    corpus: Corpus,
    pub passages: Vec<PassageRef>,
    by_id: BTreeMap<String, usize>,
    /// Aliases of the passages the model has been shown.
    pub shown: Vec<String>,
}

#[derive(Clone)]
pub struct CorpusEnv(pub Rc<RefCell<CorpusState>>);

impl CorpusEnv {
    /// Documents as `[{url, title, text}]` (the recorded-corpus format).
    pub fn from_json(text: &str) -> Result<CorpusEnv, String> {
        let raw: Vec<Value> = serde_json::from_str(text).map_err(|e| format!("corpus: {e}"))?;
        let docs: Vec<DocInput> = raw
            .iter()
            .enumerate()
            .map(|(i, d)| DocInput {
                url: d["url"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| format!("doc:{i}")),
                title: d["title"].as_str().unwrap_or_default().to_string(),
                text: d["text"].as_str().unwrap_or_default().to_string(),
                kind: d["type"].as_str().map(String::from),
            })
            .collect();
        CorpusEnv::from_docs(docs)
    }

    pub fn from_file(path: &std::path::Path) -> Result<CorpusEnv, String> {
        CorpusEnv::from_json(
            &std::fs::read_to_string(path)
                .map_err(|e| format!("corpus {}: {e}", path.display()))?,
        )
    }

    pub fn from_docs(docs: Vec<DocInput>) -> Result<CorpusEnv, String> {
        let mut corpus = Corpus::new();
        corpus.add(&docs).map_err(|e| format!("corpus: {e}"))?;
        let mut passages = Vec::new();
        let mut by_id = BTreeMap::new();
        for d in &docs {
            // Passage ids are `<url>#<n>`; find the first ordinal, then walk.
            let first = (0..2).find(|n| corpus.passage(&format!("{}#{n}", d.url)).is_some());
            let Some(mut n) = first else { continue };
            while let Some(p) = corpus.passage(&format!("{}#{n}", d.url)) {
                by_id.insert(p.id.clone(), passages.len());
                passages.push(PassageRef {
                    alias: format!("P{}", passages.len() + 1),
                    id: p.id,
                    title: p.title,
                    text: p.text,
                });
                n += 1;
            }
        }
        Ok(CorpusEnv(Rc::new(RefCell::new(CorpusState {
            corpus,
            passages,
            by_id,
            shown: Vec::new(),
        }))))
    }

    pub fn len(&self) -> usize {
        self.0.borrow().passages.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Passage indices ranked for a query, best first.
    pub fn ranked(&self, query: &str, k: usize) -> Vec<usize> {
        let st = self.0.borrow();
        let hits = st
            .corpus
            .search(&SearchOptions {
                query: query.to_string(),
                k,
                ..Default::default()
            })
            .unwrap_or_default();
        hits.iter()
            .filter_map(|h| st.by_id.get(&h.id).copied())
            .collect()
    }

    /// Render passages by index, marking them as shown.
    pub fn render(&self, indices: &[usize]) -> String {
        let mut st = self.0.borrow_mut();
        let mut out = String::new();
        let mut ids = Vec::new();
        for &i in indices {
            let p = &st.passages[i];
            out.push_str(&format!("[{}] {}\n{}\n\n", p.alias, p.title, p.text.trim()));
            ids.push((p.alias.clone(), p.id.clone()));
        }
        for (alias, id) in ids {
            if !st.shown.contains(&alias) {
                st.shown.push(alias);
            }
            let _ = st.corpus.read(&[id]);
        }
        out.trim_end().to_string()
    }

    pub fn index_of(&self, alias: &str) -> Option<usize> {
        let a = alias
            .trim()
            .trim_matches(|c| c == '[' || c == ']')
            .to_uppercase();
        self.0.borrow().passages.iter().position(|p| p.alias == a)
    }

    pub fn passage_text(&self, alias: &str) -> Option<String> {
        self.index_of(alias)
            .map(|i| self.0.borrow().passages[i].text.clone())
    }

    /// The corpus's own wording of `answer`, when some passage or title contains it
    /// (ignoring case and spacing). None when no passage does.
    pub fn surface_form(&self, answer: &str) -> Option<String> {
        let want: Vec<String> = answer
            .split_whitespace()
            .map(|w| w.to_lowercase())
            .collect();
        if want.is_empty() {
            return None;
        }
        let st = self.0.borrow();
        for p in &st.passages {
            for hay in [&p.text, &p.title] {
                let words: Vec<&str> = hay.split_whitespace().collect();
                if words.len() < want.len() {
                    continue;
                }
                for i in 0..=words.len() - want.len() {
                    let strip = |w: &str| {
                        w.trim_matches(|c: char| !c.is_alphanumeric())
                            .to_lowercase()
                    };
                    if (0..want.len()).all(|k| strip(words[i + k]) == strip(&want[k])) {
                        let found = words[i..i + want.len()].join(" ");
                        return Some(
                            found
                                .trim_matches(|c: char| {
                                    !c.is_alphanumeric() && c != '$' && c != '%'
                                })
                                .to_string(),
                        );
                    }
                }
            }
        }
        None
    }

    fn search(&self, input: &Value) -> ToolOutput {
        let query = input.get("query").and_then(Value::as_str).unwrap_or("");
        if query.trim().is_empty() {
            return ToolOutput::err("Give a `query`.");
        }
        let ranked = self.ranked(query, 6);
        if ranked.is_empty() {
            return ToolOutput::ok(format!("No passage matches \"{query}\". Search for a name or term from a passage you have read."));
        }
        ToolOutput::ok(self.render(&ranked))
    }

    fn related(&self, input: &Value) -> ToolOutput {
        let alias = input.get("passage").and_then(Value::as_str).unwrap_or("");
        let Some(i) = self.index_of(alias) else {
            return ToolOutput::err(format!(
                "No passage is named {alias}. Passages are named P1, P2, …"
            ));
        };
        let (id, hits) = {
            let st = self.0.borrow();
            let id = st.passages[i].id.clone();
            let focus = input
                .get("about")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty());
            let hits = st
                .corpus
                .bridges(std::slice::from_ref(&id), focus, 5)
                .unwrap_or_default();
            (
                id,
                hits.iter()
                    .filter_map(|h| st.by_id.get(&h.id).copied())
                    .collect::<Vec<_>>(),
            )
        };
        let _ = id;
        if hits.is_empty() {
            return ToolOutput::ok(format!(
                "No unread passage shares a name with {}. Use search with a name from it.",
                alias.to_uppercase()
            ));
        }
        ToolOutput::ok(self.render(&hits))
    }

    fn read(&self, input: &Value) -> ToolOutput {
        let alias = input.get("passage").and_then(Value::as_str).unwrap_or("");
        match self.index_of(alias) {
            Some(i) => ToolOutput::ok(self.render(&[i])),
            None => ToolOutput::err(format!(
                "No passage is named {alias}. Passages are named P1 to P{}.",
                self.len()
            )),
        }
    }
}

impl ToolSet for CorpusEnv {
    fn defs(&self) -> Vec<ToolDef> {
        vec![
            ToolDef::new("search", "Search the documents. Returns the best passages in full, each with its name ([P3]) and title. Search for one fact at a time; put names you already found into the query.", json!({"type":"object","properties":{"query":{"type":"string","minLength":1}},"required":["query"],"additionalProperties":false})).read_only(),
            ToolDef::new("related", "Passages you have not read that mention the same people, places or things as a passage you have. Use it to follow a chain: from the passage that answered one step to the passage that answers the next. `about` narrows it to what you are looking for.", json!({"type":"object","properties":{"passage":{"type":"string","minLength":1},"about":{"type":"string"}},"required":["passage"],"additionalProperties":false})).read_only(),
            ToolDef::new("read", "Show one passage again by its name (P3).", json!({"type":"object","properties":{"passage":{"type":"string","minLength":1}},"required":["passage"],"additionalProperties":false})).read_only(),
        ]
    }
    fn call(&mut self, name: &str, input: &Value) -> ToolOutput {
        match name {
            "search" => self.search(input),
            "related" => self.related(input),
            "read" => self.read(input),
            _ => ToolOutput::err(format!("Unknown tool: {name}")),
        }
    }
}

impl Environment for CorpusEnv {
    fn name(&self) -> String {
        "corpus".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus() -> CorpusEnv {
        CorpusEnv::from_json(
            r#"[
            {"url": "u/1", "title": "Vasilopita", "text": "Vasilopita is a New Year's Day bread or cake in Greece and many other areas in eastern Europe."},
            {"url": "u/2", "title": "Greece", "text": "Greece is a country in southeastern Europe. Its capital and largest city is Athens."},
            {"url": "u/3", "title": "Rosetta Stone", "text": "The Rosetta Stone is a granodiorite stele found in Egypt in 1799."}
        ]"#,
        )
        .unwrap()
    }

    #[test]
    fn passages_have_short_names_and_search_returns_them_whole() {
        let mut c = corpus();
        assert_eq!(c.len(), 3);
        let out = c
            .call("search", &json!({"query": "Vasilopita bread"}))
            .text();
        assert!(
            out.starts_with("[P1] Vasilopita\nVasilopita is a New Year's Day bread"),
            "{out}"
        );
        assert!(c.0.borrow().shown.contains(&"P1".to_string()));
        assert!(c
            .call("read", &json!({"passage": "p2"}))
            .text()
            .contains("Athens"));
        assert!(c.call("read", &json!({"passage": "P9"})).is_error);
    }

    #[test]
    fn related_follows_a_shared_name_to_the_next_hop() {
        let mut c = corpus();
        c.call("read", &json!({"passage": "P1"}));
        let out = c.call("related", &json!({"passage": "P1"})).text();
        assert!(out.contains("[P2] Greece"), "{out}");
        assert!(!out.contains("Rosetta"));
    }

    #[test]
    fn answers_are_landed_in_the_corpus_wording() {
        let c = corpus();
        assert_eq!(c.surface_form("athens").as_deref(), Some("Athens"));
        assert_eq!(
            c.surface_form("new year's day").as_deref(),
            Some("New Year's Day")
        );
        assert_eq!(c.surface_form("Paris"), None);
    }
}
