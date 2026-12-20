//! Generic Japanese prefectural law domain logic: Japanese era/date parsing, e-Gov 3-digit
//! era clean-room `law_id` and `revision_id` generation, and `law_type` mapping.
//!
//! All D1-Law internal identifiers (`jctcd`, `houcd`, `ichikey`) are strictly excluded from
//! public identifiers and paths.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;

pub const DEFAULT_USER_AGENT: &str =
    "jp-reiki-builder/0.1 (+https://github.com/noiehoie/jp-reiki-builder; polite-crawler)";
pub const MIN_REQUEST_DELAY_SECS: f64 = 0.35;
pub const DEFAULT_REQUEST_DELAY_SECS: f64 = 0.40;
pub const UNDETERMINED_DATE: &str = "2117-12-31";
pub const NO_AMENDMENT_ID: &str = "000000000000000";

static ERA_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(明治|大正|昭和|平成|令和)\s*(元|\d+)\s*年\s*(\d+)\s*月\s*(\d+)\s*日").unwrap()
});

static PROMULGATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?P<era>明治|大正|昭和|平成|令和)\s*(?P<year>元|\d+)\s*年(?:\s*(?P<month>\d+)\s*月\s*(?P<day>\d+)\s*日)?\s*(?P<organ_kind>.+?)(?:第\s*(?P<num>\d+)\s*号(?:の\s*(?P<subnum>\d+))?)?$",
    )
    .unwrap()
});

static ORGAN_SLUGS: &[(&str, &str)] = &[
    ("教育委員会", "edu"),
    ("教育長", "edudir"),
    ("人事委員会", "per"),
    ("公安委員会", "pub"),
    ("選挙管理委員会", "elec"),
    ("監査委員", "audit"),
    ("労働委員会", "labor"),
    ("地方労働委員会", "labor"),
    ("収用委員会", "exprop"),
    ("海区漁業調整委員会", "fish"),
    ("内水面漁場管理委員会", "inland"),
    ("病院局", "hosp"),
    ("企業庁", "ent"),
    ("企業局", "ent"),
    ("公営企業", "ent"),
    ("議会", "asm"),
    ("県議会", "asm"),
    ("警察本部", "pol"),
    ("市町村職員退職手当組合", "retire"),
];

static KIND_META: &[(&str, &str, &str, &str)] = &[
    ("条例", "Ordinance", "ordinance", "ord"),
    ("規則", "Rule", "rule", "rul"),
    ("管理規程", "Regulation", "regulation", "reg"),
    ("規程", "Regulation", "regulation", "reg"),
    ("訓令甲", "Directive", "directive", "dira"),
    ("訓令", "Directive", "directive", "dir"),
    ("告示", "Notice", "notice", "ntc"),
];

pub fn era_code(era: &str) -> Option<char> {
    match era {
        "明治" => Some('1'),
        "大正" => Some('2'),
        "昭和" => Some('3'),
        "平成" => Some('4'),
        "令和" => Some('5'),
        _ => None,
    }
}

pub fn era_base_year(era: &str) -> Option<u32> {
    match era {
        "明治" => Some(1867),
        "大正" => Some(1911),
        "昭和" => Some(1925),
        "平成" => Some(1988),
        "令和" => Some(2018),
        _ => None,
    }
}

/// Convert full-width ASCII digits/letters to half-width (for parsing metadata only; never statute text).
pub fn normalize_ascii_digits(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let mapped = match c {
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap_or(c),
            'Ａ'..='Ｚ' => char::from_u32(c as u32 - 'Ａ' as u32 + 'A' as u32).unwrap_or(c),
            'ａ'..='ｚ' => char::from_u32(c as u32 - 'ａ' as u32 + 'a' as u32).unwrap_or(c),
            '\u{00a0}' => ' ',
            _ => c,
        };
        out.push(mapped);
    }
    out
}

/// Parse a Japanese era date (e.g. `平成12年3月28日` or `令和元年10月7日`) into ISO `YYYY-MM-DD`.
pub fn parse_japanese_date(text: &str) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    let norm = normalize_ascii_digits(text);
    let caps = ERA_DATE_RE.captures(&norm)?;
    let era = caps.get(1)?.as_str();
    let y_s = caps.get(2)?.as_str();
    let m: u32 = caps.get(3)?.as_str().parse().ok()?;
    let d: u32 = caps.get(4)?.as_str().parse().ok()?;
    let y_num: u32 = if y_s == "元" { 1 } else { y_s.parse().ok()? };
    let west = era_base_year(era)? + y_num;
    Some(format!("{west:04}-{m:02}-{d:02}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPromulgation {
    pub raw: String,
    pub enacted_date: Option<String>,
    pub enacted_year: Option<u32>,
    /// e-Gov style 3-digit era-year shard, e.g. `412` (平成12年), `431` (平成31年), `501` (令和元年).
    pub era_year_code: String,
    /// PascalCase `law_type`: `Ordinance`, `Rule`, `Regulation`, `Directive`, `Notice`.
    pub law_type: String,
    /// kebab-case directory under `laws/`: `ordinance`, `rule`, `regulation`, `directive`, `notice`.
    pub kind_dir: String,
    pub kind_code: String,
    pub issuer: String,
    pub issuer_slug: String,
    pub number: Option<u32>,
    pub subnumber: Option<u32>,
    pub canonical_law_number: String,
}

impl ParsedPromulgation {
    /// Deterministic clean-room base `law_id`, e.g. `412-ord-006`, `431-rul-013`, `501-ord-010`.
    pub fn base_law_id(&self) -> String {
        let mut parts = vec![self.era_year_code.clone()];
        if !self.issuer_slug.is_empty() {
            parts.push(self.issuer_slug.clone());
        }
        parts.push(self.kind_code.clone());
        if let Some(num) = self.number {
            parts.push(format!("{num:03}"));
            if let Some(sub) = self.subnumber {
                parts.push(sub.to_string());
            }
        } else if let Some(date) = &self.enacted_date {
            parts.push(date.replace('-', ""));
        } else {
            parts.push("000".to_string());
        }
        parts.join("-")
    }
}

fn strip_jurisdiction_prefix<'a>(organ_part: &'a str, title_prefixes: &[String]) -> &'a str {
    for prefix in title_prefixes {
        if !prefix.is_empty() {
            if let Some(rest) = organ_part.strip_prefix(prefix.as_str()) {
                return rest.trim();
            }
        }
    }
    organ_part.trim()
}

pub fn parse_promulgation(
    promulgation_text: &str,
    title_prefixes: &[String],
    default_issuer: &str,
) -> ParsedPromulgation {
    let mut cleaned = normalize_ascii_digits(promulgation_text);
    cleaned = cleaned
        .trim()
        .trim_matches(|c: char| matches!(c, '（' | '）' | '(' | ')' | ' ' | '\u{3000}'))
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();

    let enacted_date = parse_japanese_date(&cleaned);
    let Some(caps) = PROMULGATION_RE.captures(&cleaned) else {
        let enacted_year = enacted_date
            .as_deref()
            .and_then(|d| d.get(0..4))
            .and_then(|y| y.parse().ok());
        return ParsedPromulgation {
            raw: cleaned.clone(),
            enacted_date,
            enacted_year,
            era_year_code: "000".to_string(),
            law_type: "Notice".to_string(),
            kind_dir: "notice".to_string(),
            kind_code: "oth".to_string(),
            issuer: default_issuer.to_string(),
            issuer_slug: String::new(),
            number: None,
            subnumber: None,
            canonical_law_number: cleaned,
        };
    };

    let era = caps.name("era").map_or("", |m| m.as_str());
    let y_s = caps.name("year").map_or("1", |m| m.as_str());
    let y_num: u32 = if y_s == "元" {
        1
    } else {
        y_s.parse().unwrap_or(0)
    };
    let enacted_year = era_base_year(era).map(|b| b + y_num);
    let era_year_code = match era_code(era) {
        Some(ec) => format!("{ec}{y_num:02}"),
        None => "000".to_string(),
    };

    let organ_kind = caps.name("organ_kind").map_or("", |m| m.as_str()).trim();
    let number = caps.name("num").and_then(|m| m.as_str().parse().ok());
    let subnumber = caps.name("subnum").and_then(|m| m.as_str().parse().ok());

    let mut law_type = "Notice".to_string();
    let mut kind_dir = "notice".to_string();
    let mut kind_code = "oth".to_string();
    let mut organ_part = organ_kind;

    for &(suffix, lt, kd, kc) in KIND_META {
        if let Some(prefix) = organ_kind.strip_suffix(suffix) {
            law_type = lt.to_string();
            kind_dir = kd.to_string();
            kind_code = kc.to_string();
            organ_part = prefix;
            break;
        }
    }

    let organ_part = strip_jurisdiction_prefix(organ_part, title_prefixes);
    let mut issuer = default_issuer.to_string();
    let mut issuer_slug = String::new();
    if !organ_part.is_empty() {
        let mut matched = false;
        for &(name, slug) in ORGAN_SLUGS {
            if organ_part.contains(name) {
                issuer = name.to_string();
                issuer_slug = slug.to_string();
                matched = true;
                break;
            }
        }
        if !matched {
            issuer = organ_part.to_string();
            issuer_slug = "org".to_string();
        }
    }

    ParsedPromulgation {
        raw: cleaned.clone(),
        enacted_date,
        enacted_year,
        era_year_code,
        law_type,
        kind_dir,
        kind_code,
        issuer,
        issuer_slug,
        number,
        subnumber,
        canonical_law_number: cleaned,
    }
}

/// Derive a clean-room `law_id` from an amending law number string (e.g. `令和7年3月25日条例第8号` -> `507-ord-008`).
pub fn clean_room_law_id_for_num(
    law_num: &str,
    fallback: &str,
    title_prefixes: &[String],
    default_issuer: &str,
) -> String {
    let trimmed = law_num.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    let parsed = parse_promulgation(trimmed, title_prefixes, default_issuer);
    if parsed.era_year_code == "000" && parsed.number.is_none() {
        return fallback.to_string();
    }
    parsed.base_law_id()
}

/// Assign 100% collision-free clean-room `law_id`s to a set of `(stable_key, ParsedPromulgation)`.
///
/// Two distinct laws sharing the same base ID (e.g., two unnumbered notices on the same day)
/// receive deterministic `-v1`, `-v2`, ... suffixes ordered by `stable_key`.
pub fn assign_unique_law_ids(
    records: &[(String, ParsedPromulgation)],
) -> BTreeMap<String, String> {
    let mut grouped: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (key, parsed) in records {
        let base_id = parsed.base_law_id();
        grouped
            .entry((parsed.kind_dir.clone(), base_id))
            .or_default()
            .push(key.clone());
    }
    let mut out = BTreeMap::new();
    for ((_, base_id), mut keys) in grouped {
        keys.sort();
        if keys.len() == 1 {
            out.insert(keys.remove(0), base_id);
        } else {
            for (idx, key) in keys.into_iter().enumerate() {
                out.insert(key, format!("{base_id}-v{}", idx + 1));
            }
        }
    }
    out
}

/// Compute `laws/<kebab(law_type)>/<first 3 chars of law_id>/<law_id>.md`.
pub fn law_rel_path(law_type: &str, law_id: &str) -> String {
    let dir = match law_type {
        "Ordinance" => "ordinance",
        "Rule" => "rule",
        "Regulation" => "regulation",
        "Directive" => "directive",
        "Notice" => "notice",
        other => other,
    };
    let shard: String = law_id.chars().take(3).collect();
    format!("laws/{dir}/{shard}/{law_id}.md")
}

/// Build `revision_id` matching houritsu's `<law_id>_<YYYYMMDD>_<amend_law_id>` convention.
pub fn make_revision_id(
    law_id: &str,
    enforced_or_promulgated: Option<&str>,
    amendment_law_id: Option<&str>,
    disambiguator: Option<usize>,
) -> String {
    let date_part = match enforced_or_promulgated {
        Some("undetermined") => "21171231".to_string(),
        Some(d) if d.len() >= 10 => d[..10].replace('-', ""),
        _ => "00000000".to_string(),
    };
    let amend_part = amendment_law_id
        .filter(|s| !s.is_empty())
        .unwrap_or(NO_AMENDMENT_ID);
    match disambiguator {
        Some(n) if n > 1 => format!("{law_id}_{date_part}_{amend_part}-{n}"),
        _ => format!("{law_id}_{date_part}_{amend_part}"),
    }
}

/// Clean a law title from D1-Law catalog (strip leading `○` and normalize NBSP).
pub fn clean_title(raw: &str) -> String {
    raw.replace('\u{00a0}', " ")
        .trim()
        .trim_start_matches('○')
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn era_3digit_law_ids_distinguish_heisei31_and_reiwa1() {
        let nagano_prefixes = vec!["長野県".to_string()];
        let p_h12 = parse_promulgation("平成12年3月28日条例第6号", &nagano_prefixes, "長野県");
        assert_eq!(p_h12.law_type, "Ordinance");
        assert_eq!(p_h12.era_year_code, "412");
        assert_eq!(p_h12.base_law_id(), "412-ord-006");
        assert_eq!(
            law_rel_path(&p_h12.law_type, &p_h12.base_law_id()),
            "laws/ordinance/412/412-ord-006.md"
        );

        let p_h31 = parse_promulgation("平成31年3月29日規則第13号", &nagano_prefixes, "長野県");
        let p_r01 = parse_promulgation("令和元年8月16日長野県規則第13号", &nagano_prefixes, "長野県");
        assert_eq!(p_h31.base_law_id(), "431-rul-013");
        assert_eq!(p_r01.base_law_id(), "501-rul-013");
        assert_eq!(p_r01.issuer, "長野県");
        assert_eq!(p_r01.issuer_slug, "");
        assert_ne!(p_h31.base_law_id(), p_r01.base_law_id());
    }

    #[test]
    fn parses_organ_slugs_and_subnumbers_across_prefectures() {
        let hokkaido_prefixes = vec!["北海道".to_string()];
        let p_hok = parse_promulgation("令和5年4月1日北海道教育委員会規則第2号", &hokkaido_prefixes, "北海道");
        assert_eq!(p_hok.base_law_id(), "505-edu-rul-002");
        assert_eq!(p_hok.issuer, "教育委員会");

        let nagano_prefixes = vec!["長野県".to_string()];
        let p1 = parse_promulgation("昭和35年7月15日公安委員会規則第11号", &nagano_prefixes, "長野県");
        assert_eq!(p1.base_law_id(), "335-pub-rul-011");
        assert_eq!(p1.law_type, "Rule");

        let p2 = parse_promulgation("昭和48年4月1日告示第544号の35", &nagano_prefixes, "長野県");
        assert_eq!(p2.base_law_id(), "348-ntc-544-35");
        assert_eq!(p2.law_type, "Notice");

        let p3 = parse_promulgation("昭和36年3月1日訓令甲第15号", &nagano_prefixes, "長野県");
        assert_eq!(p3.base_law_id(), "336-dira-015");
        assert_eq!(p3.law_type, "Directive");

        let p4 = parse_promulgation("昭和41年3月31日企業局管理規程第6号", &nagano_prefixes, "長野県");
        assert_eq!(p4.base_law_id(), "341-ent-reg-006");
        assert_eq!(p4.law_type, "Regulation");
    }

    #[test]
    fn revision_id_format() {
        assert_eq!(
            make_revision_id("412-ord-006", Some("2025-06-01"), Some("507-ord-008"), None),
            "412-ord-006_20250601_507-ord-008"
        );
        assert_eq!(
            make_revision_id("412-ord-006", Some("2000-03-28"), None, None),
            "412-ord-006_20000328_000000000000000"
        );
        assert_eq!(
            make_revision_id("335-ord-063", Some("undetermined"), Some("508-ord-024"), Some(2)),
            "335-ord-063_21171231_508-ord-024-2"
        );
    }
}
