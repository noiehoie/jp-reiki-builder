//! Clean-room converter from D1-Law `#mainjou` HTML into `Kohei-Wada/houritsu`-identical
//! Markdown.
//!
//! Preserves all statutory characters verbatim (full-width digits, brackets, ideographic spaces
//! such as `附　則`), omits statutory TOC (`目次`) and D1-Law proprietary UI/editorial notes,
//! clamps heading depth at `######`, separates all blocks with blank lines, and emits HTML
//! `<table>` one cell per line without `<tbody>`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};

use crate::law::{clean_title, normalize_ascii_digits, parse_japanese_date};

pub type Counts = BTreeMap<String, u64>;

pub const EXTRACT_MARK: &str = "　抄";
pub const NO_IMAGE: &str = "（図・様式省略）";

static DIGITS_THEN_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+[.)]").unwrap());

static AMENDMENT_NOTE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:一部改正|追加|全部改正|削る|見出改正|見出追加|見出削る|項移動|条移動|題名改正|章名改正|節名改正|款名改正|目名改正)〔.+〕$",
    )
    .unwrap()
});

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

static ANNEX_HEADING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:別表|様式)(?:第[0-9０-９]+(?:の[0-9０-９]+)*)?(?:[\u{3000}\s（(]|$)").unwrap()
});

static PADDING_LEFT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"padding-left\s*:\s*([0-9.]+)\s*em").unwrap());

static SUPPL_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(附[\s\u{3000}]*則)\s+（").unwrap());

static SUPPL_HEADING_LINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*附[\s\u{3000}]*則").unwrap());

static EXPLICIT_ENFORCE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(明治|大正|昭和|平成|令和)\s*(元|\d+)\s*年\s*(\d+)\s*月\s*(\d+)\s*日\s*から施行")
        .unwrap()
});

static SEL_JO_MAIN: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.jo-main").unwrap());
static SEL_MAINJOU: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div#mainjou").unwrap());
static SEL_BODY: LazyLock<Selector> = LazyLock::new(|| Selector::parse("body").unwrap());
static SEL_TR: LazyLock<Selector> = LazyLock::new(|| Selector::parse("tr").unwrap());

/// Escapes statute text that markdown would read as a list, heading, quote or setext underline.
/// Identical to `Kohei-Wada/houritsu-builder/src/render.rs::literal`.
pub fn literal(text: &str) -> String {
    let markup = match text.chars().next() {
        Some('-' | '+' | '*' | '#' | '>' | '=') => true,
        Some(c) if c.is_ascii_digit() => DIGITS_THEN_MARK.is_match(text),
        _ => false,
    };
    if markup {
        format!("\\{text}")
    } else {
        text.to_string()
    }
}

/// Escape raw HTML-like `<tag>` sequences in non-table prose that rumdl MD033 would reject,
/// keeping allowed tags (`ruby`, `rt`, `sup`, `sub`, `br`, `a`) intact.
fn escape_disallowed_angle_brackets(s: &str) -> String {
    if !s.contains('<') {
        return s.to_string();
    }
    let allowed = ["ruby", "rt", "sup", "sub", "br", "a"];
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('<') {
        out.push_str(&rest[..idx]);
        rest = &rest[idx..];
        let after_lt = &rest[1..];
        let name_part = after_lt.strip_prefix('/').unwrap_or(after_lt);
        let is_allowed = allowed.iter().any(|t| {
            let nb = name_part.as_bytes();
            let tb = t.as_bytes();
            nb.len() > tb.len()
                && nb[..tb.len()].eq_ignore_ascii_case(tb)
                && matches!(nb[tb.len()], b'>' | b' ' | b'/')
        });
        let looks_like_html_tag = name_part
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '!' || c == '?');
        if looks_like_html_tag && !is_allowed {
            out.push_str("&lt;");
            rest = &rest[1..];
        } else {
            out.push('<');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

pub fn is_excluded_element(el: ElementRef) -> bool {
    let tag = el.value().name();
    if matches!(tag, "script" | "style") {
        return true;
    }
    el.value().classes().any(|c| {
        matches!(
            c,
            "btnlistarea" | "jbnpaging" | "searchexclude" | "honbun-icon"
        )
    })
}

fn has_excluded_ancestor(el: ElementRef, stop_at: ElementRef) -> bool {
    let mut cur = Some(el);
    while let Some(e) = cur {
        if e.id() == stop_at.id() {
            return false;
        }
        if is_excluded_element(e) {
            return true;
        }
        cur = e.parent().and_then(ElementRef::wrap);
    }
    false
}

fn has_ancestor_tag(el: ElementRef, stop_at: ElementRef, tag_name: &str) -> bool {
    let mut cur = el.parent().and_then(ElementRef::wrap);
    while let Some(e) = cur {
        if e.id() == stop_at.id() {
            return false;
        }
        if e.value().name() == tag_name {
            return true;
        }
        cur = e.parent().and_then(ElementRef::wrap);
    }
    false
}

fn has_ancestor_contents_div(el: ElementRef, stop_at: ElementRef) -> bool {
    let mut cur = el.parent().and_then(ElementRef::wrap);
    while let Some(e) = cur {
        if e.id() == stop_at.id() {
            return false;
        }
        if e.value().name() == "div"
            && e.value()
                .classes()
                .any(|c| c == "contents-lineheight-2")
        {
            return true;
        }
        cur = e.parent().and_then(ElementRef::wrap);
    }
    false
}

fn push_node_text(node: ElementRef, skip_tables: bool, out: &mut String) {
    for child in node.children() {
        match child.value() {
            Node::Text(t) => out.push_str(t),
            Node::Element(_) => {
                let Some(el) = ElementRef::wrap(child) else {
                    continue;
                };
                if is_excluded_element(el) {
                    continue;
                }
                let tag = el.value().name();
                if skip_tables && tag == "table" {
                    continue;
                }
                match tag {
                    "br" => out.push('\n'),
                    "img" => {
                        let alt = el
                            .value()
                            .attr("alt")
                            .unwrap_or("")
                            .replace('\u{00a0}', " ")
                            .trim()
                            .to_string();
                        if alt.is_empty() {
                            out.push_str(NO_IMAGE);
                        } else {
                            out.push_str(&format!("（図：{alt}）"));
                        }
                    }
                    "sup" | "sub" => {
                        out.push_str(&format!("<{tag}>"));
                        push_node_text(el, skip_tables, out);
                        out.push_str(&format!("</{tag}>"));
                    }
                    "ruby" => {
                        out.push_str("<ruby>");
                        push_node_text(el, skip_tables, out);
                        out.push_str("</ruby>");
                    }
                    "rt" => {
                        out.push_str("<rt>");
                        push_node_text(el, skip_tables, out);
                        out.push_str("</rt>");
                    }
                    "rp" => {}
                    _ => push_node_text(el, skip_tables, out),
                }
            }
            _ => {}
        }
    }
}

pub fn clean_text_from_node(node: ElementRef, skip_tables: bool) -> String {
    let mut raw = String::new();
    push_node_text(node, skip_tables, &mut raw);
    let norm = raw
        .replace('\u{00a0}', " ")
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    norm.split('\n')
        .map(|l| l.trim_end_matches([' ', '\t']))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn join_single_line(s: &str) -> String {
    s.split('\n')
        .map(|l| l.trim_matches([' ', '\t']))
        .collect::<String>()
        .trim()
        .to_string()
}

fn normalize_suppl_heading(s: &str) -> String {
    let joined = join_single_line(s);
    SUPPL_SPACE_RE.replace(&joined, "${1}（").into_owned()
}

fn escape_html_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let allowed = ["ruby", "rt", "sup", "sub", "br"];
    while let Some(idx) = rest.find(['&', '<', '>']) {
        out.push_str(&rest[..idx]);
        let ch = rest.as_bytes()[idx];
        rest = &rest[idx..];
        if ch == b'&' {
            out.push_str("&amp;");
            rest = &rest[1..];
        } else if ch == b'<' {
            let after_lt = &rest[1..];
            let name_part = after_lt.strip_prefix('/').unwrap_or(after_lt);
            let is_allowed = allowed.iter().any(|t| {
                let nb = name_part.as_bytes();
                let tb = t.as_bytes();
                nb.len() > tb.len()
                    && nb[..tb.len()].eq_ignore_ascii_case(tb)
                    && matches!(nb[tb.len()], b'>' | b' ' | b'/')
            });
            if is_allowed {
                if let Some(end) = rest.find('>') {
                    out.push_str(&rest[..=end]);
                    rest = &rest[end + 1..];
                    continue;
                }
            }
            out.push_str("&lt;");
            rest = &rest[1..];
        } else {
            out.push_str("&gt;");
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

pub fn render_html_table(table: ElementRef, indent: &str) -> Option<String> {
    let mut lines = vec!["<table>".to_string()];
    let mut row_count = 0usize;

    for tr in table.select(&SEL_TR) {
        if has_ancestor_tag(tr, table, "table") {
            continue;
        }
        if tr.value().classes().any(|c| c == "topRow") {
            continue;
        }
        let style = tr
            .value()
            .attr("style")
            .unwrap_or("")
            .replace(' ', "")
            .to_ascii_lowercase();
        if style.contains("visibility:hidden") || style.contains("display:none") {
            continue;
        }

        let mut cells = Vec::new();
        for child in tr.children() {
            let Some(cell) = ElementRef::wrap(child) else {
                continue;
            };
            let tag = cell.value().name();
            if tag != "th" && tag != "td" {
                continue;
            }
            let mut attrs = String::new();
            for attr in ["rowspan", "colspan"] {
                if let Some(val) = cell.value().attr(attr) {
                    if let Ok(n) = val.trim().parse::<u32>() {
                        if n > 1 {
                            attrs.push_str(&format!(" {attr}=\"{n}\""));
                        }
                    }
                }
            }
            let block_children: Vec<ElementRef> = cell
                .children()
                .filter_map(ElementRef::wrap)
                .filter(|c| matches!(c.value().name(), "p" | "div"))
                .collect();
            let cell_text = if !block_children.is_empty() {
                block_children
                    .into_iter()
                    .map(|p| clean_text_from_node(p, false))
                    .filter(|t| !t.is_empty())
                    .map(|t| escape_html_cell(&t).replace('\n', "<br>"))
                    .collect::<Vec<_>>()
                    .join("<br>")
            } else {
                escape_html_cell(&clean_text_from_node(cell, false)).replace('\n', "<br>")
            };
            cells.push(format!("<{tag}{attrs}>{cell_text}</{tag}>"));
        }

        if !cells.is_empty() {
            row_count += 1;
            lines.push("<tr>".to_string());
            lines.extend(cells);
            lines.push("</tr>".to_string());
        }
    }

    if row_count == 0 {
        return None;
    }
    lines.push("</table>".to_string());
    Some(
        lines
            .into_iter()
            .map(|l| format!("{indent}{l}"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub fn is_editorial_note(prefix: &str, text: &str) -> bool {
    let bytes = prefix.as_bytes();
    if bytes.len() >= 4
        && matches!(
            bytes[2],
            b'h' | b's' | b'k' | b'b' | b'd' | b'm' | b'p' | b'z'
        )
        && bytes[3] == b'W'
    {
        return true;
    }
    AMENDMENT_NOTE_RE.is_match(&normalize_ascii_digits(text))
}

pub fn is_omitted_header_or_toc(prefix: &str) -> bool {
    prefix.starts_with("h:zA")
        || prefix.starts_with("h:zB")
        || prefix.starts_with("h:pE")
        || prefix.starts_with("h:dG")
        || prefix.starts_with("h:dH")
}

fn padding_left_em(style: &str) -> f64 {
    PADDING_LEFT_RE
        .captures(style)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0.0)
}

pub fn find_mainjou_root(doc: &Html) -> ElementRef<'_> {
    doc.select(&SEL_JO_MAIN)
        .next()
        .or_else(|| doc.select(&SEL_MAINJOU).next())
        .or_else(|| doc.select(&SEL_BODY).next())
        .unwrap_or_else(|| doc.root_element())
}

/// Walk the `#mainjou` DOM in document order, collecting top-level tables and `div.contents-lineheight-2` blocks.
pub fn collect_mainjou_elements(root: ElementRef<'_>) -> Vec<ElementRef<'_>> {
    let mut out = Vec::new();
    for desc in root.descendants() {
        let Some(el) = ElementRef::wrap(desc) else {
            continue;
        };
        if el.id() == root.id() {
            continue;
        }
        if is_excluded_element(el) || has_excluded_ancestor(el, root) {
            continue;
        }
        let tag = el.value().name();
        if tag == "table" {
            if !has_ancestor_tag(el, root, "table") && !has_ancestor_contents_div(el, root) {
                out.push(el);
            }
        } else if tag == "div"
            && el
                .value()
                .classes()
                .any(|c| c == "contents-lineheight-2")
            && !has_ancestor_tag(el, root, "table")
            && !has_ancestor_contents_div(el, root)
        {
            out.push(el);
        }
    }
    out
}

pub struct Rendered {
    pub markdown: String,
    pub extract: bool,
    pub clean_title: String,
    pub unknown: Counts,
}

/// Render D1-Law `#mainjou` HTML into houritsu-identical Markdown body (starting at `# <title>`).
pub fn render_mainjou(mainjou_html: &str, title: &str) -> Rendered {
    let doc = Html::parse_document(mainjou_html);
    let root = find_mainjou_root(&doc);
    let elements = collect_mainjou_elements(root);

    let cleaned_title = clean_title(title);
    let is_extract = cleaned_title.ends_with("　抄") || cleaned_title.ends_with(" 抄");
    let (fm_title, h1_title) = if is_extract {
        let stripped = cleaned_title
            .trim_end_matches("抄")
            .trim_end_matches([' ', '\u{3000}'])
            .to_string();
        let h1 = format!("{stripped}{EXTRACT_MARK}");
        (stripped, h1)
    } else {
        (cleaned_title.clone(), cleaned_title)
    };

    let mut blocks: Vec<String> = vec![format!("# {h1_title}")];
    let mut pending_caption: Option<String> = None;
    let unknown: Counts = BTreeMap::new();

    // Track structural heading hierarchy so heading levels always step by +1 (MD001) and clamp at 6.
    let mut has_part = false;
    let mut has_chapter = false;
    let mut has_section = false;
    let mut has_subsection = false;
    let mut in_suppl = false;
    let mut article_level: usize = 2;
    let mut last_heading_level: usize = 1;
    let mut list_pad_stack: Vec<u32> = Vec::new();

    let emit_heading = |blocks: &mut Vec<String>,
                        last_lvl: &mut usize,
                        pad_stack: &mut Vec<u32>,
                        target: usize,
                        text: &str| {
        if text.is_empty() {
            return;
        }
        pad_stack.clear();
        let clamped = target.min((*last_lvl) + 1).clamp(2, 6);
        blocks.push(format!("{} {}", "#".repeat(clamped), text));
        *last_lvl = clamped;
    };

    let emit_plain = |blocks: &mut Vec<String>, pad_stack: &mut Vec<u32>, text: &str| {
        if !text.is_empty() {
            pad_stack.clear();
            blocks.push(escape_disallowed_angle_brackets(&literal(text)));
        }
    };

    for el in elements {
        if el.value().name() == "table" {
            if let Some(cap) = pending_caption.take() {
                emit_plain(&mut blocks, &mut list_pad_stack, &cap);
            }
            if let Some(tbl) = render_html_table(el, "") {
                list_pad_stack.clear();
                blocks.push(tbl);
            }
            continue;
        }

        let inner_tables: Vec<ElementRef> = el
            .descendants()
            .filter_map(ElementRef::wrap)
            .filter(|n| n.value().name() == "table" && !has_ancestor_tag(*n, el, "table"))
            .collect();
        if !inner_tables.is_empty() {
            if let Some(cap) = pending_caption.take() {
                emit_plain(&mut blocks, &mut list_pad_stack, &cap);
            }
            let pre = join_single_line(&clean_text_from_node(el, true));
            if !pre.is_empty() {
                emit_plain(&mut blocks, &mut list_pad_stack, &pre);
            }
            for tbl_el in inner_tables {
                if let Some(tbl) = render_html_table(tbl_el, "") {
                    list_pad_stack.clear();
                    blocks.push(tbl);
                }
            }
            continue;
        }

        let did = el.value().attr("id").unwrap_or("");
        let prefix: String = did.chars().take(6).collect();
        let style = el.value().attr("style").unwrap_or("");
        let text = clean_text_from_node(el, false);
        if text.is_empty() {
            continue;
        }

        // 1. Exclude D1-Law inline editorial notes
        if is_editorial_note(&prefix, &text) {
            continue;
        }
        // 2. Exclude repeated title, law-number line, decree sentence, and statutory TOC
        if is_omitted_header_or_toc(&prefix) {
            continue;
        }
        // 3. Preamble (前文)
        if prefix.starts_with("h:mI") {
            let line = join_single_line(&text);
            emit_plain(&mut blocks, &mut list_pad_stack, &line);
            continue;
        }
        // 4. Structural containers: Part / Chapter / Section / Subsection / Division
        if prefix == "h:hK10" {
            has_part = true;
            has_chapter = false;
            has_section = false;
            has_subsection = false;
            let lvl = if in_suppl { 3 } else { 2 };
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                lvl,
                &join_single_line(&text),
            );
            article_level = last_heading_level + 1;
            continue;
        }
        if prefix == "h:hK20" {
            has_chapter = true;
            has_section = false;
            has_subsection = false;
            let lvl = (if in_suppl { 3 } else { 2 }) + usize::from(has_part);
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                lvl,
                &join_single_line(&text),
            );
            article_level = last_heading_level + 1;
            continue;
        }
        if prefix == "h:hK30" {
            has_section = true;
            has_subsection = false;
            let lvl = (if in_suppl { 3 } else { 2 })
                + usize::from(has_part)
                + usize::from(has_chapter);
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                lvl,
                &join_single_line(&text),
            );
            article_level = last_heading_level + 1;
            continue;
        }
        if prefix == "h:hK40" {
            has_subsection = true;
            let lvl = (if in_suppl { 3 } else { 2 })
                + usize::from(has_part)
                + usize::from(has_chapter)
                + usize::from(has_section);
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                lvl,
                &join_single_line(&text),
            );
            article_level = last_heading_level + 1;
            continue;
        }
        if prefix == "h:hK50" {
            let lvl = (if in_suppl { 3 } else { 2 })
                + usize::from(has_part)
                + usize::from(has_chapter)
                + usize::from(has_section)
                + usize::from(has_subsection);
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                lvl,
                &join_single_line(&text),
            );
            article_level = last_heading_level + 1;
            continue;
        }

        // 5. Supplementary provisions (附　則)
        if prefix.starts_with("h:sO") || prefix.starts_with("h:kO") {
            if let Some(cap) = pending_caption.take() {
                emit_plain(&mut blocks, &mut list_pad_stack, &cap);
            }
            in_suppl = true;
            has_part = false;
            has_chapter = false;
            has_section = false;
            has_subsection = false;
            article_level = 3;
            let h = normalize_suppl_heading(&text);
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                2,
                &h,
            );
            continue;
        }

        // 6. Annex / Appended table / Form heading (別表 / 様式)
        if prefix.starts_with("h:bO")
            || prefix.starts_with("h:bA")
            || ANNEX_HEADING_RE.is_match(&text)
        {
            if let Some(cap) = pending_caption.take() {
                emit_plain(&mut blocks, &mut list_pad_stack, &cap);
            }
            let lvl = if in_suppl && prefix.starts_with("h:s") {
                3
            } else {
                2
            };
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                lvl,
                &join_single_line(&text),
            );
            continue;
        }

        // 7. Article / supplementary caption: e.g. （定義）
        if matches!(prefix.as_str(), "h:hL10" | "h:sL10" | "h:kL10") {
            if let Some(cap) = pending_caption.take() {
                emit_plain(&mut blocks, &mut list_pad_stack, &cap);
            }
            pending_caption = Some(join_single_line(&text));
            continue;
        }

        // 8. Article / paragraph / item body
        let clean_line = join_single_line(&text);
        let is_article_prefix = prefix.is_empty()
            || prefix.starts_with("h:hL")
            || prefix.starts_with("h:sL")
            || prefix.starts_with("h:kL");
        if is_article_prefix {
            if let Some(caps) = ARTICLE_START_RE.captures(&clean_line) {
                let art_label = caps.get(1).map_or("", |m| m.as_str());
                let art_body = caps.get(2).map_or("", |m| m.as_str()).trim();
                let heading = match pending_caption.take() {
                    Some(cap) => format!("{art_label}{cap}"),
                    None => art_label.to_string(),
                };
                emit_heading(
                    &mut blocks,
                    &mut last_heading_level,
                    &mut list_pad_stack,
                    article_level,
                    &heading,
                );
                if !art_body.is_empty() {
                    emit_plain(&mut blocks, &mut list_pad_stack, art_body);
                }
                continue;
            }
        }
        if ARTICLE_ONLY_RE.is_match(&clean_line) {
            let heading = match pending_caption.take() {
                Some(cap) => format!("{clean_line}{cap}"),
                None => clean_line,
            };
            emit_heading(
                &mut blocks,
                &mut last_heading_level,
                &mut list_pad_stack,
                article_level,
                &heading,
            );
            continue;
        }

        if let Some(cap) = pending_caption.take() {
            emit_plain(&mut blocks, &mut list_pad_stack, &cap);
        }

        // 9. List items: (１), ア, (ア), a ...
        if let Some(caps) = ITEM_RE.captures(&clean_line) {
            let pad_t = (padding_left_em(style) * 10.0).round() as u32;
            while list_pad_stack.last().is_some_and(|&top| top > pad_t) {
                list_pad_stack.pop();
            }
            if list_pad_stack.last() != Some(&pad_t) {
                list_pad_stack.push(pad_t);
            }
            let depth = list_pad_stack.len().saturating_sub(1);
            let indent = "  ".repeat(depth);
            let marker = caps.get(1).map_or("", |m| m.as_str());
            let rest = caps.get(2).map_or("", |m| m.as_str()).trim();
            let item_text = format!("{marker} {rest}").trim_end_matches(' ').to_string();
            let escaped = escape_disallowed_angle_brackets(&literal(&item_text));
            blocks.push(format!("{indent}- {escaped}"));
            continue;
        }

        // 10. Numbered paragraph: ２ 本文 (full-width digit preserved verbatim)
        if let Some(caps) = PARA_NUM_RE.captures(&clean_line) {
            let pnum = caps.get(1).map_or("", |m| m.as_str());
            let rest = caps.get(2).map_or("", |m| m.as_str()).trim();
            let ptext = format!("{pnum} {rest}");
            emit_plain(&mut blocks, &mut list_pad_stack, &ptext);
            continue;
        }

        emit_plain(&mut blocks, &mut list_pad_stack, &clean_line);
    }

    if let Some(cap) = pending_caption.take() {
        emit_plain(&mut blocks, &mut list_pad_stack, &cap);
    }

    Rendered {
        markdown: blocks.join("\n\n") + "\n",
        extract: is_extract,
        clean_title: fm_title,
        unknown,
    }
}

/// Extract the effective date from the LAST supplementary provision (`^\s*附[\s\u3000]*則`)
/// in `#mainjou` when `#leftpanel-tabcontent2` is unavailable or only carries a `状態` snapshot date.
pub fn extract_enforced_date_from_suppl(
    mainjou_html: &str,
    promulgated_date: Option<&str>,
) -> Option<String> {
    let doc = Html::parse_document(mainjou_html);
    let root = find_mainjou_root(&doc);
    let elements = collect_mainjou_elements(root);

    let mut last_suppl_lines: Vec<String> = Vec::new();
    let mut in_last_suppl = false;
    for el in elements {
        if el.value().name() == "table" {
            continue;
        }
        let did = el.value().attr("id").unwrap_or("");
        let prefix: String = did.chars().take(6).collect();
        let text = clean_text_from_node(el, true);
        if text.is_empty() || is_editorial_note(&prefix, &text) {
            continue;
        }
        if prefix.starts_with("h:sO")
            || prefix.starts_with("h:kO")
            || SUPPL_HEADING_LINE_RE.is_match(&text)
        {
            last_suppl_lines.clear();
            in_last_suppl = true;
            continue;
        }
        if prefix.starts_with("h:bO") || prefix.starts_with("h:bA") {
            in_last_suppl = false;
            continue;
        }
        if in_last_suppl && last_suppl_lines.len() < 4 {
            last_suppl_lines.push(normalize_ascii_digits(&text));
        }
    }

    if last_suppl_lines.is_empty() {
        return None;
    }
    let joined = last_suppl_lines.join(" ");
    if joined.contains("ただし") {
        return None;
    }
    let matches: Vec<String> = EXPLICIT_ENFORCE_RE
        .find_iter(&joined)
        .filter_map(|m| parse_japanese_date(m.as_str()))
        .collect();
    if matches.len() == 1 {
        return Some(matches[0].clone());
    }
    if matches.is_empty() && joined.contains("公布の日から施行") {
        return promulgated_date.map(str::to_string);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_chapter_article_items_table_and_suppl_verbatim() {
        let html = r#"
        <div id="mainjou"><div class="jo-main">
          <div id="h:zA10" class="contents-lineheight-2">テスト条例</div>
          <div id="h:zB10" class="contents-lineheight-2">平成12年3月28日条例第6号</div>
          <div id="h:dG10" class="contents-lineheight-2">目次</div>
          <div id="h:hK20" class="contents-lineheight-2">第１章　総則</div>
          <div id="h:hL10" class="contents-lineheight-2">（定義）</div>
          <div id="h:hL20" class="contents-lineheight-2">第１条　この条例は、目的とする。</div>
          <div id="h:hW20" class="contents-lineheight-2">一部改正〔令和7年条例第8号〕</div>
          <div id="h:hL30" class="contents-lineheight-2">２　前項の規定は適用しない。</div>
          <div id="h:hL40" class="contents-lineheight-2" style="padding-left:2em">(１)　国</div>
          <div id="h:hL50" class="contents-lineheight-2" style="padding-left:3em">ア　内閣</div>
          <table><tr class="topRow"><td>skip</td></tr><tr><td rowspan="2">甲</td><td>乙</td></tr></table>
          <div id="h:kO10" class="contents-lineheight-2">附　則 （令和７年３月25日条例第８号）</div>
          <div id="h:kL20" class="contents-lineheight-2">この条例は、令和７年６月１日から施行する。</div>
        </div></div>"#;
        let r = render_mainjou(html, "○テスト条例");
        assert!(!r.extract);
        assert_eq!(r.clean_title, "テスト条例");
        assert_eq!(
            r.markdown,
            concat!(
                "# テスト条例\n\n",
                "## 第１章　総則\n\n",
                "### 第１条（定義）\n\n",
                "この条例は、目的とする。\n\n",
                "２ 前項の規定は適用しない。\n\n",
                "- (１) 国\n\n",
                "  - ア 内閣\n\n",
                "<table>\n<tr>\n<td rowspan=\"2\">甲</td>\n<td>乙</td>\n</tr>\n</table>\n\n",
                "## 附　則（令和７年３月25日条例第８号）\n\n",
                "この条例は、令和７年６月１日から施行する。\n",
            )
        );
        assert_eq!(
            extract_enforced_date_from_suppl(html, Some("2025-03-25")).as_deref(),
            Some("2025-06-01")
        );
    }

    #[test]
    fn literal_escapes_leading_markdown_syntax() {
        assert_eq!(literal("- 項目"), "\\- 項目");
        assert_eq!(literal("# 注"), "\\# 注");
        assert_eq!(literal("1. 一"), "\\1. 一");
        assert_eq!(literal("本文"), "本文");
    }
}
