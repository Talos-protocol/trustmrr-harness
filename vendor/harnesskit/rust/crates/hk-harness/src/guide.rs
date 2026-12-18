//! The user guide, inside the engine.
//!
//! `harnesskit guide` prints it, so an agent (or a person on a plane) can look up how a kit,
//! a setting or a command works without the web. The `build` kit reads it through its `guide`
//! tool: what it tells a person about HarnessKit comes from these pages, not from memory.

use hk_kernel::tool::{ToolDef, ToolOutput, ToolSet};
use serde_json::{json, Value};

pub struct Page {
    pub file: &'static str,
    /// The page's short name: its file name without the number and `.md` (`kits`, `custom-kits`).
    pub slug: &'static str,
    pub text: &'static str,
}

macro_rules! page {
    ($file:literal, $slug:literal) => {
        Page {
            file: $file,
            slug: $slug,
            text: include_str!(concat!("../../../../docs/guide/", $file)),
        }
    };
}

pub const PAGES: &[Page] = &[
    page!("README.md", "start"),
    page!("01-install.md", "install"),
    page!("02-quickstart.md", "quickstart"),
    page!("03-agents.md", "agents"),
    page!("04-kits.md", "kits"),
    page!("05-models.md", "models"),
    page!("06-teams.md", "teams"),
    page!("07-skills.md", "skills"),
    page!("08-memory-and-board.md", "memory-and-board"),
    page!("09-hooks-and-policy.md", "hooks-and-policy"),
    page!("10-custom-kits.md", "custom-kits"),
    page!("11-build-a-kit.md", "build-a-kit"),
    page!("12-test-a-kit.md", "test-a-kit"),
    page!("13-use-your-kit.md", "use-your-kit"),
    page!("14-kit-cookbook.md", "kit-cookbook"),
    page!("15-from-code.md", "from-code"),
    page!("16-configuration.md", "configuration"),
    page!("17-commands.md", "commands"),
    page!("18-runs.md", "runs"),
    page!("19-troubleshooting.md", "troubleshooting"),
];

/// GitHub's anchor for a heading.
pub fn anchor(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

impl Page {
    pub fn title(&self) -> String {
        let h = self
            .text
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .unwrap_or(self.slug);
        match h.split_once('·') {
            Some((n, rest)) if n.trim().chars().all(|c| c.is_ascii_digit()) => {
                rest.trim().to_string()
            }
            _ => h.trim().to_string(),
        }
    }

    /// The page's sections: (depth, heading, first line, one past the last line).
    fn sections(&self) -> Vec<(usize, String, usize, usize)> {
        let lines: Vec<&str> = self.text.lines().collect();
        let mut heads: Vec<(usize, String, usize)> = Vec::new();
        let mut fenced = false;
        for (i, l) in lines.iter().enumerate() {
            if l.trim_start().starts_with("```") {
                fenced = !fenced;
            }
            if fenced {
                continue;
            }
            let depth = l.chars().take_while(|c| *c == '#').count();
            if (2..=4).contains(&depth) && l[depth..].starts_with(' ') {
                heads.push((depth, l[depth..].trim().to_string(), i));
            }
        }
        heads
            .iter()
            .enumerate()
            .map(|(n, (depth, text, start))| {
                let end = heads[n + 1..]
                    .iter()
                    .find(|(d, _, _)| d <= depth)
                    .map(|(_, _, s)| *s)
                    .unwrap_or(lines.len());
                (*depth, text.clone(), *start, end)
            })
            .collect()
    }

    fn section(&self, want: &str) -> Option<String> {
        let want = anchor(want);
        let lines: Vec<&str> = self.text.lines().collect();
        let all = self.sections();
        let hit = all
            .iter()
            .find(|(_, h, _, _)| anchor(h) == want)
            .or_else(|| all.iter().find(|(_, h, _, _)| anchor(h).contains(&want)))?;
        Some(lines[hit.2..hit.3].join("\n").trim_end().to_string())
    }
}

/// Every page with its sections: what there is to read.
pub fn index() -> String {
    let mut out = String::from(
        "The HarnessKit user guide. Read a page with its name (`kits`), or one section of it (`kits#solve`).\n",
    );
    for p in PAGES {
        out.push_str(&format!("\n{}  ·  {}\n", p.slug, p.title()));
        for (depth, h, _, _) in p.sections() {
            if depth == 2 {
                out.push_str(&format!("    #{}\n", anchor(&h)));
            }
        }
    }
    out
}

fn find_page(name: &str) -> Option<&'static Page> {
    let n = name.trim().trim_end_matches(".md").to_lowercase();
    let bare = n.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-');
    PAGES
        .iter()
        .find(|p| p.slug == n || p.slug == bare || p.file.trim_end_matches(".md") == n)
        .or_else(|| {
            n.parse::<usize>().ok().and_then(|i| {
                PAGES
                    .iter()
                    .find(|p| p.file.starts_with(&format!("{i:02}-")))
            })
        })
        .or_else(|| {
            PAGES
                .iter()
                .find(|p| !bare.is_empty() && p.slug.contains(bare))
        })
}

/// A page (`kits`, `04-kits.md`, `4`) or one of its sections (`kits#solve`).
pub fn lookup(topic: &str) -> Result<String, String> {
    let (name, section) = match topic.split_once('#') {
        Some((n, s)) => (n, Some(s)),
        None => (topic, None),
    };
    let page = find_page(name).ok_or_else(|| {
        format!(
            "There is no guide page \"{name}\". The pages: {}.",
            PAGES.iter().map(|p| p.slug).collect::<Vec<_>>().join(", ")
        )
    })?;
    match section.filter(|s| !s.trim().is_empty()) {
        None => Ok(page.text.trim_end().to_string()),
        Some(s) => page.section(s).ok_or_else(|| {
            format!(
                "The page {} has no section \"{s}\". Its sections: {}.",
                page.slug,
                page.sections()
                    .iter()
                    .filter(|(d, _, _, _)| *d <= 3)
                    .map(|(_, h, _, _)| format!("#{}", anchor(h)))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }),
    }
}

/// The sections that say the most about the words asked for, best first.
pub fn search(query: &str, max: usize) -> String {
    let words: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|w| w.len() > 1)
        .map(String::from)
        .collect();
    if words.is_empty() {
        return "Give one or more words to search for.".into();
    }
    let mut hits: Vec<(usize, String, String)> = Vec::new();
    for p in PAGES {
        let lines: Vec<&str> = p.text.lines().collect();
        for (_, h, start, end) in p.sections() {
            let body = lines[start..end].join("\n").to_lowercase();
            let distinct = words.iter().filter(|w| body.contains(w.as_str())).count();
            if distinct == 0 {
                continue;
            }
            let total: usize = words.iter().map(|w| body.matches(w.as_str()).count()).sum();
            let in_heading = words
                .iter()
                .filter(|w| h.to_lowercase().contains(w.as_str()))
                .count();
            let line = lines[start + 1..end]
                .iter()
                .find(|l| {
                    let l = l.to_lowercase();
                    words.iter().any(|w| l.contains(w.as_str()))
                })
                .map(|l| l.trim().chars().take(160).collect::<String>())
                .unwrap_or_default();
            hits.push((
                distinct * 100 + in_heading * 40 + total.min(20),
                format!("{}#{}", p.slug, anchor(&h)),
                line,
            ));
        }
    }
    if hits.is_empty() {
        return format!("Nothing in the guide mentions \"{query}\".");
    }
    hits.sort_by_key(|h| std::cmp::Reverse(h.0));
    hits.truncate(max);
    hits.iter()
        .map(|(_, at, line)| format!("{at}\n    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The guide as a tool: `guide` with a topic, words to search for, or nothing for the index.
pub struct GuideTools;

impl ToolSet for GuideTools {
    fn defs(&self) -> Vec<ToolDef> {
        vec![ToolDef::new(
            "guide",
            "Read HarnessKit's user guide: how kits, specs, checks, the ladder, hooks, settings and commands work. With no arguments it lists the pages and their sections. Read the page before you rely on a detail of HarnessKit.",
            json!({ "type": "object", "properties": {
                "topic": { "type": "string", "description": "A page (`custom-kits`) or one section (`custom-kits#every-field`)." },
                "search": { "type": "string", "description": "Words to look for across the guide." } },
              "additionalProperties": false }),
        )
        .read_only()]
    }
    fn call(&mut self, name: &str, input: &Value) -> ToolOutput {
        if name != "guide" {
            return ToolOutput::err(format!("Unknown tool: {name}"));
        }
        let text = |k: &str| input[k].as_str().map(str::trim).filter(|s| !s.is_empty());
        match (text("topic"), text("search")) {
            (Some(t), _) => match lookup(t) {
                Ok(page) => ToolOutput::ok(page),
                Err(e) => ToolOutput::err(e),
            },
            (None, Some(q)) => ToolOutput::ok(search(q, 8)),
            (None, None) => ToolOutput::ok(index()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_guide_page_is_in_the_engine() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|f| f.ends_with(".md"))
            .collect();
        on_disk.sort();
        let mut listed: Vec<String> = PAGES.iter().map(|p| p.file.to_string()).collect();
        listed.sort();
        assert_eq!(on_disk, listed, "add new guide pages to guide::PAGES");
    }

    #[test]
    fn a_page_and_a_section_can_be_read() {
        assert!(lookup("kits").unwrap().contains("# 4 · The kits"));
        assert!(lookup("04-kits.md").unwrap().contains("The kits"));
        let section = lookup("custom-kits#every-field").unwrap();
        assert!(section.starts_with("## Every field"), "{section}");
        assert!(!section.contains("## Using your kit"));
        assert!(lookup("nope").unwrap_err().contains("custom-kits"));
        assert!(lookup("kits#nope").unwrap_err().contains("#choosing-well"));
    }

    #[test]
    fn search_finds_the_section() {
        let hits = search("irreversible landing", 5);
        assert!(hits.contains("custom-kits#"), "{hits}");
        assert!(index().contains("custom-kits  ·  Your own kit"));
    }
}
