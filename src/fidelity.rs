//! Text fidelity gate mirroring `Kohei-Wada/houritsu-builder/src/fidelity.rs`.
//!
//! Enforces "the statute text is never changed": the non-ASCII-whitespace characters extracted
//! from the clean-room `#mainjou` DOM must equal those extracted from the generated Markdown
//! body character for character.

use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html};

use crate::render::{
    clean_text_from_node, collect_mainjou_elements, find_mainjou_root, is_editorial_note,
    is_omitted_header_or_toc, render_html_table, NO_IMAGE,
};

static ARTICLE_START_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(第[0-9０-９]+条(?:の[0-9０-９]+)*)[\u{3000}\s]+(.*)$").unwrap()
});
static ARTICLE_ONLY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(第[0-9０-９]+条(?:の[0-9０-９]+)*)$").unwrap());
static ITEM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^([（(][0-9０-９]+[）)](?:の[0-9０-９]+)*|[アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヲン]|[（(][アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヲン][）)]|[a-zａ-ｚ]|[（(][a-zａ-ｚ][）)])[\u{3000}\s]+(.*)$",
    )
    .unwrap()
});
static PARA_NUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([0-9０-９]+)[\u{3000}\s]+(.*)$").unwrap());
static DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d").unwrap());

#[derive(Debug)]
pub struct FidelityError(pub String);

impl std::fmt::Display for FidelityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FidelityError {}

fn retain_non_ascii_ws(s: &mut String) {
    s.retain(|c| !matches!(c, ' ' | '\t' | '\r' | '\n'));
}

fn has_ancestor_table(el: ElementRef, stop_at: ElementRef) -> bool {
    let mut cur = el.parent().and_then(ElementRef::wrap);
    while let Some(e) = cur {
        if e.id() == stop_at.id() {
            return false;
        }
        if e.value().name() == "table" {
            return true;
        }
        cur = e.parent().and_then(ElementRef::wrap);
    }
    false
}

/// Extract expected statutory characters (non-ASCII-ws) from `#mainjou` HTML independently of
/// markdown formatting, accounting only for intentional clean-room exclusions (UI chrome,
/// inline editorial notes, omitted TOC/header lines) and `ArticleCaption` -> `ArticleTitle` order.
pub fn html_statute_text(mainjou_html: &str) -> String {
    let doc = Html::parse_document(mainjou_html);
    let root = find_mainjou_root(&doc);
    let elements = collect_mainjou_elements(root);

    let mut out = String::new();
    let mut pending_caption: Option<String> = None;

    for el in elements {
        if el.value().name() == "table" {
            if let Some(cap) = pending_caption.take() {
                out.push_str(&cap);
            }
            if let Some(tbl) = render_html_table(el, "") {
                push_without_tags(&tbl, &mut out);
            }
            continue;
        }

        let inner_tables: Vec<ElementRef> = el
            .descendants()
            .filter_map(ElementRef::wrap)
            .filter(|n| n.value().name() == "table" && !has_ancestor_table(*n, el))
            .collect();
        if !inner_tables.is_empty() {
            if let Some(cap) = pending_caption.take() {
                out.push_str(&cap);
            }
            out.push_str(&clean_text_from_node(el, true));
            for t in inner_tables {
                if let Some(tbl) = render_html_table(t, "") {
                    push_without_tags(&tbl, &mut out);
                }
            }
            continue;
        }

        let did = el.value().attr("id").unwrap_or("");
        let prefix: String = did.chars().take(6).collect();
        let text = clean_text_from_node(el, false);
        if text.is_empty() || is_editorial_note(&prefix, &text) || is_omitted_header_or_toc(&prefix)
        {
            continue;
        }
        if prefix.starts_with("h:sO") || prefix.starts_with("h:kO") {
            if let Some(cap) = pending_caption.take() {
                out.push_str(&cap);
            }
            out.push_str(&text);
            continue;
        }
        if matches!(prefix.as_str(), "h:hL10" | "h:sL10" | "h:kL10") {
            if let Some(cap) = pending_caption.take() {
                out.push_str(&cap);
            }
            pending_caption = Some(text);
            continue;
        }
        let joined: String = text.split('\n').map(str::trim).collect();
        let is_art_prefix = prefix.is_empty()
            || prefix.starts_with("h:hL")
            || prefix.starts_with("h:sL")
            || prefix.starts_with("h:kL");
        if is_art_prefix {
            if let Some(caps) = ARTICLE_START_RE.captures(&joined) {
                out.push_str(caps.get(1).map_or("", |m| m.as_str()));
                if let Some(cap) = pending_caption.take() {
                    out.push_str(&cap);
                }
                out.push_str(caps.get(2).map_or("", |m| m.as_str()));
                continue;
            }
        }
        if ARTICLE_ONLY_RE.is_match(&joined) {
            out.push_str(&joined);
            if let Some(cap) = pending_caption.take() {
                out.push_str(&cap);
            }
            continue;
        }
        if let Some(cap) = pending_caption.take() {
            out.push_str(&cap);
        }
        if let Some(caps) = ITEM_RE.captures(&joined) {
            out.push_str(caps.get(1).map_or("", |m| m.as_str()));
            out.push_str(caps.get(2).map_or("", |m| m.as_str()));
        } else if let Some(caps) = PARA_NUM_RE.captures(&joined) {
            out.push_str(caps.get(1).map_or("", |m| m.as_str()));
            out.push_str(caps.get(2).map_or("", |m| m.as_str()));
        } else {
            out.push_str(&joined);
        }
    }
    if let Some(cap) = pending_caption.take() {
        out.push_str(&cap);
    }
    let mut untagged = String::with_capacity(out.len());
    push_without_tags(&out.replace(NO_IMAGE, ""), &mut untagged);
    let mut final_s = untagged
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    retain_non_ascii_ws(&mut final_s);
    final_s
}

fn without_frontmatter(md: &str) -> &str {
    if let Some(rest) = md.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---\n") {
            return &rest[end + 5..];
        }
    }
    md
}

fn unescape(line: &str) -> &str {
    let rest = line.trim_start_matches(' ');
    if let Some(after) = rest.strip_prefix('\\') {
        if after.starts_with(['-', '+', '*', '#', '>', '=']) || DIGIT.is_match(after) {
            return after;
        }
    }
    line
}

fn strip_prefix(line: &str) -> &str {
    let hashes = line.len() - line.trim_start_matches('#').len();
    if (1..=6).contains(&hashes) {
        return line[hashes..].strip_prefix(' ').unwrap_or(line);
    }
    let rest = line.trim_start_matches(' ');
    match rest.strip_prefix('-') {
        Some(after) if after.starts_with(' ') => &after[1..],
        Some("") => "",
        _ => line,
    }
}

const TAGS: [&str; 9] = ["ruby", "rt", "sup", "sub", "table", "tr", "th", "td", "br"];

fn tag_len(s: &str) -> Option<usize> {
    let name = s.strip_prefix('<')?;
    let name = name.strip_prefix('/').unwrap_or(name);
    let t = TAGS
        .iter()
        .find(|t| name.starts_with(**t) && name[t.len()..].starts_with(['>', ' ']))?;
    let after = &name[t.len()..];
    Some(s.len() - after.len() + after.find('>')? + 1)
}

fn push_without_tags(line: &str, out: &mut String) {
    let mut rest = line;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        match tag_len(rest) {
            Some(n) => rest = &rest[n..],
            None => {
                out.push('<');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
}

/// Extract statutory characters (non-ASCII-ws) from rendered Markdown body (excluding H1 title line).
pub fn md_statute_text(md: &str) -> String {
    let body = without_frontmatter(md);
    let mut joined = String::with_capacity(body.len());
    let mut skipped_h1 = false;
    for line in body.split('\n') {
        if !skipped_h1 {
            if line.starts_with("# ") {
                skipped_h1 = true;
                continue;
            }
            if line.trim().is_empty() {
                continue;
            }
        }
        let line = unescape(strip_prefix(line));
        let cleaned = line.replace(NO_IMAGE, "");
        push_without_tags(&cleaned, &mut joined);
    }
    let mut out = joined
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    retain_non_ascii_ws(&mut out);
    out
}

pub fn check(mainjou_html: &str, md: &str, label: &str) -> anyhow::Result<()> {
    let a = html_statute_text(mainjou_html);
    let b = md_statute_text(md);
    if a == b {
        return Ok(());
    }
    let (ac, bc): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let i = ac
        .iter()
        .zip(&bc)
        .position(|(x, y)| x != y)
        .unwrap_or(ac.len().min(bc.len()));
    let around = |s: &[char]| -> String {
        s[i.saturating_sub(20).min(s.len())..(i + 20).min(s.len())]
            .iter()
            .collect()
    };
    Err(FidelityError(format!(
        "{label}: text mismatch at char {i}: html={:?} md={:?}",
        around(&ac),
        around(&bc)
    ))
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render_mainjou;

    #[test]
    fn fidelity_passes_valid_render_and_catches_dropped_char() {
        let html = r#"<div id="mainjou"><div class="jo-main">
          <div id="h:hL10" class="contents-lineheight-2">（目的）</div>
          <div id="h:hL20" class="contents-lineheight-2">第１条　この条例は、テストである。</div>
          <div id="h:hL30" class="contents-lineheight-2">２　前項の規定は、適用しない。</div>
          <div id="h:hL40" class="contents-lineheight-2" style="padding-left:2em">(１)　項目Ａ</div>
        </div></div>"#;
        let r = render_mainjou(html, "テスト条例");
        check(html, &r.markdown, "ok").unwrap();
        let mutated = r.markdown.replacen("項目Ａ", "項目", 1);
        assert!(check(html, &mutated, "mut").is_err());
    }
}
