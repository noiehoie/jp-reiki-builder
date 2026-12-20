//! YAML frontmatter generator matching `Kohei-Wada/houritsu-builder/src/frontmatter.rs` 100%.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::py::{json_str, truthy};

static DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap());

/// Undetermined future enforcement dates use the 2117 placeholder (`2117-12-30` or `2117-12-31`).
pub fn undetermined(date: &str) -> bool {
    date > "2100"
}

fn is_date(s: &str) -> bool {
    DATE.is_match(s)
}

fn v(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "null".to_string(),
        Some(Value::String(s)) if is_date(s) => s.clone(),
        Some(Value::String(s)) => json_str(s),
        Some(Value::Bool(b)) => json_str(if *b { "True" } else { "False" }),
        Some(other) => json_str(&other.to_string()),
    }
}

pub fn frontmatter(
    law_info: &Value,
    rev: &Value,
    extract: bool,
    official_source_url: &str,
) -> String {
    let mut out = vec!["---".to_string()];
    for (k, val) in [
        ("law_id", Some(&law_info["law_id"])),
        ("law_num", law_info.get("law_num")),
        ("title", rev.get("law_title")),
        ("title_kana", rev.get("law_title_kana")),
        ("abbrev", rev.get("abbrev")),
        (
            "law_type",
            truthy(rev.get("law_type")).or(law_info.get("law_type")),
        ),
        ("category", rev.get("category")),
        ("revision_id", Some(&rev["law_revision_id"])),
    ] {
        out.push(format!("{k}: {}", v(val)));
    }
    if extract {
        out.push("extract: true".to_string());
    }
    out.push("amendment:".to_string());
    for (k, key) in [
        ("law_id", "amendment_law_id"),
        ("law_num", "amendment_law_num"),
        ("title", "amendment_law_title"),
        ("promulgated", "amendment_promulgate_date"),
    ] {
        out.push(format!("  {k}: {}", v(rev.get(key))));
    }
    let enforced = rev.get("amendment_enforcement_date");
    out.push(format!(
        "  enforced: {}",
        match enforced.and_then(Value::as_str) {
            Some(d) if undetermined(d) => json_str("undetermined"),
            _ => v(enforced),
        }
    ));
    if let Some(comment) = truthy(rev.get("amendment_enforcement_comment")) {
        out.push(format!("  enforcement_comment: {}", v(Some(comment))));
    }
    out.push(format!("source: {}", json_str(official_source_url)));
    out.push("---".to_string());
    out.push(String::new());
    out.push(String::new());
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TEST_SOURCE_URL: &str =
        "https://www.pref.nagano.lg.jp/koho/mokuteki/jyoureikenpou.html";

    fn law_info() -> Value {
        json!({"law_id": "412-ord-006", "law_num": "平成12年3月28日条例第6号", "law_type": "Ordinance"})
    }

    fn rev() -> Value {
        json!({
            "law_revision_id": "412-ord-006_20250601_507-ord-008",
            "law_title": "情報公開条例",
            "law_title_kana": null,
            "abbrev": null,
            "law_type": "Ordinance",
            "category": null,
            "amendment_law_id": "507-ord-008",
            "amendment_law_num": "令和7年3月25日条例第8号",
            "amendment_law_title": "職員の給与等に関する条例等の一部を改正する条例",
            "amendment_promulgate_date": "2025-03-25",
            "amendment_enforcement_date": "2025-06-01",
            "repeal_status": "None",
            "current_revision_status": "CurrentEnforced",
        })
    }

    #[test]
    fn exact_11_key_order_and_types() {
        assert_eq!(
            frontmatter(&law_info(), &rev(), false, TEST_SOURCE_URL),
            "---\n\
             law_id: \"412-ord-006\"\n\
             law_num: \"平成12年3月28日条例第6号\"\n\
             title: \"情報公開条例\"\n\
             title_kana: null\n\
             abbrev: null\n\
             law_type: \"Ordinance\"\n\
             category: null\n\
             revision_id: \"412-ord-006_20250601_507-ord-008\"\n\
             amendment:\n  \
             law_id: \"507-ord-008\"\n  \
             law_num: \"令和7年3月25日条例第8号\"\n  \
             title: \"職員の給与等に関する条例等の一部を改正する条例\"\n  \
             promulgated: 2025-03-25\n  \
             enforced: 2025-06-01\n\
             source: \"https://www.pref.nagano.lg.jp/koho/mokuteki/jyoureikenpou.html\"\n\
             ---\n\n"
        );
    }

    #[test]
    fn unamended_keeps_amendment_block_with_nulls() {
        let r = json!({
            "law_revision_id": "412-ord-006_20000328_000000000000000",
            "law_title": "情報公開条例",
            "law_title_kana": null,
            "abbrev": null,
            "law_type": "Ordinance",
            "category": null,
            "amendment_law_id": null,
            "amendment_law_num": null,
            "amendment_law_title": null,
            "amendment_promulgate_date": "2000-03-28",
            "amendment_enforcement_date": "2000-03-28",
        });
        let out = frontmatter(&law_info(), &r, false, TEST_SOURCE_URL);
        assert!(out.contains("amendment:\n  law_id: null\n  law_num: null\n  title: null\n  promulgated: 2000-03-28\n  enforced: 2000-03-28\n"));
    }

    #[test]
    fn undetermined_and_extract() {
        let mut r = rev();
        r["amendment_enforcement_date"] = json!("2117-12-31");
        r["amendment_enforcement_comment"] = json!("政令で定める日");
        let out = frontmatter(&law_info(), &r, true, TEST_SOURCE_URL);
        assert!(out.contains("revision_id: \"412-ord-006_20250601_507-ord-008\"\nextract: true\namendment:\n"));
        assert!(out.contains("  enforced: \"undetermined\"\n  enforcement_comment: \"政令で定める日\"\nsource:"));
    }
}
