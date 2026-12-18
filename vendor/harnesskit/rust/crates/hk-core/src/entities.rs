//! Deterministic entity extraction and normalization.
//!
//! Entities link memories that talk about the same thing, so a question about one finds the
//! others through the entity graph even when their wording differs. Without a model, the
//! extractor takes what is reliably a name: text in backticks or quotes, code identifiers
//! (`compute_total`, `QuerySet.update`, `getUser`), and runs of capitalized words ("Universal
//! Studios Hollywood", "Ana"), skipping the first word of a sentence unless it starts a longer
//! run. Callers can pass entities explicitly; both sets are normalized the same way.

use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// Most entities kept per item.
pub const MAX_ENTITIES: usize = 32;

static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"`([^`\n]{2,60})`|"([^"\n]{2,60})"|“([^”\n]{2,60})”|'([A-Z][^'\n]{1,58})'"#)
        .expect("valid regex")
});
static IDENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+|[a-z][a-z0-9]*_[a-z0-9_]+|[a-z]+[A-Z][A-Za-z0-9]*|[A-Z][a-z0-9]+[A-Z][A-Za-z0-9]*)\b").expect("valid regex")
});
static CAPS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[A-Z][A-Za-z0-9&'-]*(?:\s+(?:of|de|la|the|&)?\s*[A-Z][A-Za-z0-9&'-]*)*")
        .expect("valid regex")
});

/// Capitalized words that are rarely names on their own.
const COMMON: &[&str] = &[
    "a",
    "about",
    "after",
    "also",
    "an",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "but",
    "by",
    "can",
    "could",
    "did",
    "do",
    "does",
    "for",
    "from",
    "have",
    "he",
    "her",
    "here",
    "his",
    "how",
    "i",
    "i'd",
    "i'll",
    "i'm",
    "i've",
    "if",
    "in",
    "is",
    "it",
    "it's",
    "its",
    "just",
    "let",
    "let's",
    "may",
    "maybe",
    "me",
    "my",
    "no",
    "not",
    "now",
    "of",
    "ok",
    "okay",
    "on",
    "or",
    "our",
    "please",
    "she",
    "should",
    "so",
    "some",
    "sure",
    "thank",
    "thanks",
    "that",
    "the",
    "their",
    "then",
    "there",
    "these",
    "they",
    "this",
    "to",
    "we",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "why",
    "will",
    "with",
    "would",
    "yes",
    "you",
    "your",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// Normalize an entity name: lowercase, inner whitespace collapsed, surrounding punctuation
/// trimmed. Empty when nothing is left.
pub fn normalize(name: &str) -> String {
    let lower = name.to_lowercase();
    let collapsed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '_')
        .to_string()
}

fn sentence_start(text: &str, at: usize) -> bool {
    let before = text[..at].trim_end();
    before.is_empty() || before.ends_with(['.', '!', '?', ':', '\n', '"', '(', '-', '*', '#'])
}

/// Entities in `text`, normalized, deduplicated and sorted, at most [`MAX_ENTITIES`].
pub fn extract(text: &str) -> Vec<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    let add = |s: &str, out: &mut BTreeSet<String>| {
        let n = normalize(s);
        if n.len() >= 2 && n.len() <= 80 && !COMMON.contains(&n.as_str()) {
            out.insert(n);
        }
    };
    for c in QUOTED.captures_iter(text) {
        if let Some(m) = (1..=4).find_map(|i| c.get(i)) {
            add(m.as_str(), &mut out);
        }
    }
    for m in IDENT.find_iter(text) {
        add(m.as_str(), &mut out);
    }
    for m in CAPS.find_iter(text) {
        let words: Vec<&str> = m.as_str().split_whitespace().collect();
        let first_common = COMMON.contains(&words[0].to_lowercase().as_str());
        let at_start = sentence_start(text, m.start());
        let phrase = if (first_common || at_start) && words.len() > 1 {
            // Drop a sentence-initial or common first word: "Yesterday Ana went" → "Ana".
            words[1..].join(" ")
        } else if at_start || first_common {
            continue;
        } else {
            words.join(" ")
        };
        let trimmed = phrase
            .trim_start_matches(|c: char| c == '&' || c.is_whitespace())
            .to_string();
        if !trimmed.is_empty() {
            add(&trimmed, &mut out);
        }
    }
    out.into_iter().take(MAX_ENTITIES).collect()
}

/// Word n-grams (1 to 4 words) of `query`, normalized, for looking up entities a query names.
pub fn query_ngrams(query: &str) -> Vec<String> {
    let words: Vec<String> = query
        .split(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | '?' | '!' | '(' | ')' | '"' | '`')
        })
        .map(normalize)
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = BTreeSet::new();
    for n in 1..=4 {
        for w in words.windows(n) {
            let g = w.join(" ");
            if !(n == 1 && COMMON.contains(&g.as_str())) {
                out.insert(g);
            }
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_names_identifiers_and_quotes() {
        let e = extract("Yesterday Ana and I went to Universal Studios Hollywood for the 'Summer Nights' festival. The fix is in `billing.apply_discount`; compute_total and getUser were fine.");
        for want in [
            "ana",
            "universal studios hollywood",
            "summer nights",
            "billing.apply_discount",
            "compute_total",
            "getuser",
        ] {
            assert!(e.contains(&want.to_string()), "{want} in {e:?}");
        }
        assert!(!e.contains(&"yesterday".to_string()));
        assert!(!e.contains(&"the".to_string()));
        assert_eq!(extract("The. I. You."), Vec::<String>::new());
        assert_eq!(normalize("  Ana  Lopez! "), "ana lopez");
        assert_eq!(extract(&"Name ".repeat(5)).len(), 1);
    }

    #[test]
    fn query_ngrams_cover_multiword_names() {
        let g = query_ngrams("When did I visit Universal Studios Hollywood?");
        assert!(g.contains(&"universal studios hollywood".to_string()));
        assert!(g.contains(&"hollywood".to_string()));
        assert!(!g.contains(&"i".to_string()));
    }
}
