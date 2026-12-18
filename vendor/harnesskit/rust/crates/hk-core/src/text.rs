//! Tokenization and string interning shared by every index.
//!
//! The tokenizer splits identifiers the way people search for them: `getQuerySet` and
//! `get_query_set` both yield `get`, `query`, `set`, plus the joined form (`getqueryset`), so a
//! query in prose finds code and a query that names the identifier finds it exactly.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Words dropped from both documents and queries.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "else", "for", "from", "if", "in",
    "is", "it", "not", "of", "on", "or", "that", "the", "then", "this", "to", "was", "we", "were",
    "what", "when", "which", "with", "you",
];

fn is_stopword(w: &str) -> bool {
    STOPWORDS.binary_search(&w).is_ok()
}

/// Call `emit` with each search term of `text`, in order, without allocating per term.
///
/// Rules: split camelCase and ACRONYMWord boundaries, split on anything that is not a letter or
/// digit, lowercase, keep terms of two or more characters that are not stopwords. For each
/// identifier made of several parts, the joined lowercase form follows its parts.
pub fn for_each_term(text: &str, mut emit: impl FnMut(&str)) {
    if text.is_ascii() {
        terms_ascii(text.as_bytes(), &mut emit);
    } else {
        terms_unicode(text, &mut emit);
    }
}

/// Append the search terms of `text` to `out`.
pub fn tokenize_into(text: &str, out: &mut Vec<String>) {
    for_each_term(text, |t| out.push(t.to_owned()));
}

/// The same rules as [`terms_unicode`], on bytes, for ASCII text (almost all code).
fn terms_ascii(text: &[u8], emit: &mut dyn FnMut(&str)) {
    // The text is ASCII, so pushing bytes as chars keeps the buffers valid UTF-8 without checks.
    let mut word = String::with_capacity(32);
    let mut joined = String::with_capacity(64);
    let mut parts = 0usize;
    let mut prev: Option<u8> = None;
    fn flush_part(
        word: &mut String,
        emit: &mut dyn FnMut(&str),
        parts: &mut usize,
        joined: &mut String,
    ) {
        if word.is_empty() {
            return;
        }
        word.make_ascii_lowercase();
        joined.push_str(word);
        *parts += 1;
        if word.len() >= 2 && !is_stopword(word) {
            emit(word);
        }
        word.clear();
    }
    fn flush_ident(emit: &mut dyn FnMut(&str), parts: &mut usize, joined: &mut String) {
        if *parts > 1 && joined.len() >= 2 && !is_stopword(joined) {
            emit(joined);
        }
        joined.clear();
        *parts = 0;
    }
    for (i, &c) in text.iter().enumerate() {
        if c.is_ascii_alphanumeric() {
            if let Some(p) = prev {
                let next = text.get(i + 1).copied();
                let camel =
                    (p.is_ascii_lowercase() || p.is_ascii_digit()) && c.is_ascii_uppercase();
                let acronym = p.is_ascii_uppercase()
                    && c.is_ascii_uppercase()
                    && next.is_some_and(|n| n.is_ascii_lowercase());
                if (camel || acronym) && !word.is_empty() {
                    flush_part(&mut word, emit, &mut parts, &mut joined);
                }
            }
            word.push(c as char);
            prev = Some(c);
        } else if c == b'_' {
            if !word.is_empty() {
                flush_part(&mut word, emit, &mut parts, &mut joined);
            }
            prev = Some(c);
        } else {
            flush_part(&mut word, emit, &mut parts, &mut joined);
            flush_ident(emit, &mut parts, &mut joined);
            prev = None;
        }
    }
    flush_part(&mut word, emit, &mut parts, &mut joined);
    flush_ident(emit, &mut parts, &mut joined);
}

/// The general tokenizer, for text with non-ASCII characters.
fn terms_unicode(text: &str, emit: &mut dyn FnMut(&str)) {
    let mut word = String::new();
    let mut parts = 0usize;
    let mut joined = String::new();
    let mut prev: Option<char> = None;
    let mut chars = text.chars().peekable();
    let flush_part =
        |word: &mut String, emit: &mut dyn FnMut(&str), parts: &mut usize, joined: &mut String| {
            if word.is_empty() {
                return;
            }
            let lw = word.to_lowercase();
            joined.push_str(&lw);
            *parts += 1;
            if lw.chars().count() >= 2 && !is_stopword(&lw) {
                emit(&lw);
            }
            word.clear();
        };
    let flush_ident = |emit: &mut dyn FnMut(&str), parts: &mut usize, joined: &mut String| {
        if *parts > 1 && joined.chars().count() >= 2 && !is_stopword(joined) {
            emit(joined);
        }
        joined.clear();
        *parts = 0;
    };
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() {
            if let Some(p) = prev {
                let next = chars.peek().copied();
                let camel = (p.is_lowercase() || p.is_numeric()) && c.is_uppercase();
                let acronym =
                    p.is_uppercase() && c.is_uppercase() && next.is_some_and(|n| n.is_lowercase());
                if (camel || acronym) && !word.is_empty() {
                    flush_part(&mut word, emit, &mut parts, &mut joined);
                }
            }
            word.push(c);
            prev = Some(c);
        } else if c == '_' {
            // An underscore separates parts of one identifier.
            if !word.is_empty() {
                flush_part(&mut word, emit, &mut parts, &mut joined);
            }
            prev = Some(c);
        } else {
            flush_part(&mut word, emit, &mut parts, &mut joined);
            flush_ident(emit, &mut parts, &mut joined);
            prev = None;
        }
    }
    flush_part(&mut word, emit, &mut parts, &mut joined);
    flush_ident(emit, &mut parts, &mut joined);
}

/// The search terms of `text`.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut v = Vec::new();
    tokenize_into(text, &mut v);
    v
}

/// A light suffix stemmer for prose (memories, notes, conversations): strips common English
/// inflections so "refunds", "refunded" and "refunding" meet "refund". Identifiers are not
/// stemmed by the code index; prose indexes apply this after [`for_each_term`]. Words of four
/// characters or fewer, and words with digits, are left alone.
pub fn stem(word: &str) -> &str {
    const SUFFIXES: &[&str] = &["ingly", "edly", "ing", "ies", "ied", "ed", "es", "s", "ly"];
    if word.len() <= 4 || word.bytes().any(|b| b.is_ascii_digit()) || !word.is_ascii() {
        return word;
    }
    for suf in SUFFIXES {
        if word.len() > suf.len() + 2 && word.ends_with(suf) {
            if *suf == "s" && (word.ends_with("ss") || word.ends_with("us") || word.ends_with("is"))
            {
                return word;
            }
            return &word[..word.len() - suf.len()];
        }
    }
    word
}

/// Call `emit` with each stemmed search term of `text` (see [`stem`]).
pub fn for_each_prose_term(text: &str, mut emit: impl FnMut(&str)) {
    for_each_term(text, |t| emit(stem(t)));
}

/// Maps strings to dense ids. Ids are stable for the life of an interner (and of its snapshot);
/// rankings never depend on id values, only on the strings, so two interners with different
/// histories give identical answers.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Interner {
    strings: Vec<String>,
    #[serde(skip)]
    ids: HashMap<String, u32>,
}

impl Interner {
    /// Rebuild the lookup table after deserialization.
    pub fn rebuild(&mut self) {
        self.ids = self
            .strings
            .iter()
            .enumerate()
            .map(|(i, s)| (s.clone(), i as u32))
            .collect();
    }

    /// An interner holding `strings` with ids in order. Duplicates keep their first id.
    pub fn from_strings(strings: Vec<String>) -> Interner {
        let mut i = Interner {
            strings,
            ids: HashMap::new(),
        };
        i.rebuild();
        i
    }

    /// The strings with ids `start..`, in id order (what was added since `len()` was `start`).
    pub fn strings_from(&self, start: usize) -> &[String] {
        &self.strings[start.min(self.strings.len())..]
    }

    /// Append `strings` (they must be new); returns false, changing nothing, if any is known.
    pub fn extend_new(&mut self, strings: &[String]) -> bool {
        if strings.iter().any(|s| self.ids.contains_key(s)) {
            return false;
        }
        for s in strings {
            self.intern(s);
        }
        true
    }

    /// The id of `s`, adding it if new.
    pub fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.ids.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_owned());
        self.ids.insert(s.to_owned(), id);
        id
    }

    /// The id of `s`, if known.
    pub fn get(&self, s: &str) -> Option<u32> {
        self.ids.get(s).copied()
    }

    /// The string for `id`.
    pub fn resolve(&self, id: u32) -> &str {
        &self.strings[id as usize]
    }

    /// Number of distinct strings.
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
}

/// Rough token count of text as models see it (about four characters per token). Used for
/// budgets; exact tokenizer counts differ by model and are not needed for packing decisions.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopwords_are_sorted_for_binary_search() {
        let mut s = STOPWORDS.to_vec();
        s.sort_unstable();
        assert_eq!(s, STOPWORDS);
    }

    #[test]
    fn splits_camel_snake_and_acronyms() {
        assert_eq!(
            tokenize("getQuerySet"),
            vec!["get", "query", "set", "getqueryset"]
        );
        assert_eq!(
            tokenize("get_query_set"),
            vec!["get", "query", "set", "getqueryset"]
        );
        assert_eq!(
            tokenize("HTTPResponse"),
            vec!["http", "response", "httpresponse"]
        );
        assert_eq!(tokenize("parse2D"), vec!["parse2", "parse2d"]);
        assert_eq!(
            tokenize("The model is a QuerySet."),
            vec!["model", "query", "set", "queryset"]
        );
        assert_eq!(tokenize("x y __init__"), vec!["init"]);
        assert_eq!(tokenize("Größe überprüfen"), vec!["größe", "überprüfen"]);
    }

    #[test]
    fn ascii_fast_path_matches_the_general_tokenizer() {
        let alphabet = b"aZ_ 9.bQ(xY)__Kk0-:\n\tHTTPSserver_getURLForID";
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for len in 0..400 {
            let s: String = (0..len % 97)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    alphabet[(seed % alphabet.len() as u64) as usize] as char
                })
                .collect();
            let (mut a, mut b): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
            terms_ascii(s.as_bytes(), &mut |t| a.push(t.to_owned()));
            terms_unicode(&s, &mut |t| b.push(t.to_owned()));
            assert_eq!(a, b, "{s:?}");
        }
    }

    #[test]
    fn interner_round_trips() {
        let mut i = Interner::default();
        let a = i.intern("alpha");
        let b = i.intern("beta");
        assert_eq!(i.intern("alpha"), a);
        assert_eq!(i.resolve(b), "beta");
        assert_eq!(i.get("gamma"), None);
        let mut j: Interner = bincode::deserialize(&bincode::serialize(&i).unwrap()).unwrap();
        j.rebuild();
        assert_eq!(j.get("beta"), Some(b));
    }

    #[test]
    fn light_stemmer() {
        for (w, s) in [
            ("refunds", "refund"),
            ("refunded", "refund"),
            ("refunding", "refund"),
            ("class", "class"),
            ("status", "status"),
            ("cats", "cats"),
            ("v2s", "v2s"),
            ("analysis", "analysis"),
        ] {
            assert_eq!(stem(w), s, "{w}");
        }
        let mut v = Vec::new();
        for_each_prose_term("Refunds were charged", |t| v.push(t.to_string()));
        assert_eq!(v, vec!["refund", "charg"]);
    }
}
