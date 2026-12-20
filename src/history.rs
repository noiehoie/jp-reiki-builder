//! Revision loading, grouping, ordering, and commit message generation mirroring
//! `Kohei-Wada/houritsu-builder/src/history.rs` line for line.
//!
//! Commit trailers are strictly `Amendment-Law-Id:` and `Enforced:` only (zero custom trailers,
//! zero `改正の趣旨:` body section).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use crate::cache::Cache;
use crate::frontmatter::undetermined;
use crate::law::law_rel_path;
use crate::py::{or_str, truthy};

fn as_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

#[derive(Clone, Debug)]
pub struct Revision {
    pub law_id: String,
    pub law_num: String,
    pub law_type: String,
    pub law_info: Arc<Value>,
    pub rev: Value,
}

impl Revision {
    pub fn revision_id(&self) -> &str {
        self.rev["law_revision_id"].as_str().unwrap_or_default()
    }

    pub fn title(&self) -> &str {
        as_str(truthy(self.rev.get("law_title"))).unwrap_or(&self.law_id)
    }

    pub fn amendment_law_id(&self) -> &str {
        as_str(truthy(self.rev.get("amendment_law_id"))).unwrap_or(&self.law_id)
    }

    pub fn enforced(&self) -> Option<&str> {
        as_str(self.rev.get("amendment_enforcement_date"))
    }

    pub fn enforcement_comment(&self) -> Option<&str> {
        as_str(truthy(self.rev.get("amendment_enforcement_comment")))
    }

    pub fn promulgated(&self) -> Option<&str> {
        as_str(self.rev.get("amendment_promulgate_date"))
    }

    /// Not in force on `today` (JST). By date, mirroring `houritsu-builder`.
    pub fn upcoming(&self, today: &str) -> bool {
        match self.enforced().filter(|d| !d.is_empty()) {
            Some(d) => d > today,
            None => self.status() == Some("UnEnforced"),
        }
    }

    pub fn repealed(&self) -> bool {
        self.status() == Some("Repeal")
            || as_str(self.rev.get("repeal_status")).is_some_and(|s| !s.is_empty() && s != "None")
    }

    fn status(&self) -> Option<&str> {
        as_str(self.rev.get("current_revision_status"))
    }

    pub fn path(&self) -> String {
        law_rel_path(&self.law_type, &self.law_id)
    }
}

pub struct Group {
    pub amendment_law_id: String,
    pub enforced: Option<String>,
    pub enforcement_comment: Option<String>,
    pub revisions: Vec<Revision>,
}

impl Group {
    pub fn upcoming(&self, today: &str) -> bool {
        self.revisions.iter().any(|r| r.upcoming(today))
    }

    pub fn commit_date(&self) -> String {
        or_str(
            self.enforced.as_deref(),
            or_str(self.revisions[0].promulgated(), "1970-01-02"),
        )
        .to_string()
    }

    pub fn author(&self) -> String {
        let first = &self.revisions[0];
        match as_str(truthy(first.rev.get("amendment_law_num"))) {
            Some(num) => num.to_string(),
            None if first.amendment_law_id() == first.law_id => first.law_num.clone(),
            None => first.amendment_law_id().to_string(),
        }
    }

    /// Exact commit message template of `Kohei-Wada/houritsu-builder/src/history.rs`.
    pub fn message(&self) -> String {
        let first = &self.revisions[0];
        let rev = &first.rev;
        let title = or_str(as_str(rev.get("amendment_law_title")), first.title());
        let mut lines = vec![
            format!("{title} 施行"),
            String::new(),
            format!(
                "改正法令: {}",
                or_str(as_str(rev.get("amendment_law_num")), "不明")
            ),
            format!(
                "公布日: {}",
                or_str(as_str(rev.get("amendment_promulgate_date")), "不明")
            ),
            format!(
                "施行日: {}{}",
                match self.enforced.as_deref() {
                    Some(d) if !d.is_empty() && !undetermined(d) => d,
                    _ => "未定",
                },
                as_str(truthy(rev.get("amendment_enforcement_comment")))
                    .map_or(String::new(), |c| format!("（{c}）"))
            ),
            String::new(),
            "変更された法令:".to_string(),
        ];
        for r in &self.revisions {
            lines.push(format!(
                "- {}（{}）{}",
                r.title(),
                r.law_num,
                if r.repealed() { "（廃止）" } else { "" }
            ));
        }
        lines.push(String::new());
        lines.push(format!("Amendment-Law-Id: {}", self.amendment_law_id));
        lines.push(format!(
            "Enforced: {}",
            match self.enforced.as_deref() {
                Some(d) if undetermined(d) => "undetermined",
                d => or_str(d, "unknown"),
            }
        ));
        lines.join("\n") + "\n"
    }
}

pub struct Loaded {
    pub revisions: Vec<Revision>,
    pub excluded: Vec<String>,
    pub skipped: Vec<String>,
}

pub fn load_revisions(cache: &Cache, law_type: Option<&str>) -> anyhow::Result<Loaded> {
    let mut loaded = Loaded {
        revisions: vec![],
        excluded: vec![],
        skipped: vec![],
    };
    let not_found = cache.not_found()?;
    for path in cache.revision_files()? {
        let mut doc = cache.read(&path)?;
        let info = Arc::new(doc["law_info"].take());
        if let Some(t) = law_type.filter(|t| !t.is_empty()) {
            if as_str(info.get("law_type")) != Some(t) {
                continue;
            }
        }
        let law_id = info["law_id"].as_str().unwrap_or_default().to_string();
        let law_num = or_str(as_str(info.get("law_num")), "").to_string();
        let mut revs: Vec<Revision> = match doc["revisions"].take() {
            Value::Array(a) => a,
            _ => vec![],
        }
        .into_iter()
        .map(|r| Revision {
            law_id: law_id.clone(),
            law_num: law_num.clone(),
            law_type: as_str(truthy(r.get("law_type")).or(info.get("law_type")))
                .unwrap_or_default()
                .to_string(),
            law_info: info.clone(),
            rev: r,
        })
        .collect();
        if revs.is_empty() {
            continue;
        }
        let missing: HashSet<String> = revs
            .iter()
            .filter(|r| !r.repealed() && !cache.data_path(r.revision_id()).exists())
            .map(|r| r.revision_id().to_string())
            .collect();
        if missing.iter().any(|m| !not_found.contains(m)) {
            loaded.excluded.push(law_id);
            continue;
        }
        revs.sort_by_cached_key(order);
        for r in revs {
            if missing.contains(r.revision_id()) {
                loaded.skipped.push(r.revision_id().to_string());
            } else {
                loaded.revisions.push(r);
            }
        }
    }
    Ok(loaded)
}

fn order(r: &Revision) -> (String, String, String, String) {
    (
        or_str(r.enforced(), or_str(r.promulgated(), "")).to_string(),
        or_str(r.promulgated(), "").to_string(),
        r.amendment_law_id().to_string(),
        r.enforcement_comment().unwrap_or("").to_string(),
    )
}

fn drop_redundant_repeals(mut revisions: Vec<Revision>) -> Vec<Revision> {
    revisions.sort_by_cached_key(order);
    let (mut alive, mut repealed) = (HashSet::new(), HashSet::new());
    let mut kept = vec![];
    for r in revisions {
        if repealed.contains(&r.law_id) {
            continue;
        }
        if r.repealed() {
            if !alive.remove(&r.law_id) {
                continue;
            }
            repealed.insert(r.law_id.clone());
        } else {
            alive.insert(r.law_id.clone());
        }
        kept.push(r);
    }
    kept
}

pub fn plan(revisions: Vec<Revision>, today: &str) -> (Vec<Group>, Vec<Group>) {
    let mut groups: Vec<Group> = vec![];
    let mut index: HashMap<(Option<String>, Option<String>, String), usize> = HashMap::new();
    for r in drop_redundant_repeals(revisions) {
        let key = (
            r.enforced().map(str::to_string),
            r.enforcement_comment().map(str::to_string),
            r.amendment_law_id().to_string(),
        );
        let i = *index.entry(key).or_insert_with(|| {
            groups.push(Group {
                amendment_law_id: r.amendment_law_id().to_string(),
                enforced: r.enforced().map(str::to_string),
                enforcement_comment: r.enforcement_comment().map(str::to_string),
                revisions: vec![],
            });
            groups.len() - 1
        });
        groups[i].revisions.push(r);
    }
    for g in &mut groups {
        g.revisions.sort_by_cached_key(Revision::path);
    }
    groups.sort_by_cached_key(|g| {
        (
            g.commit_date(),
            or_str(g.revisions[0].promulgated(), "").to_string(),
            g.amendment_law_id.clone(),
            g.enforcement_comment.clone().unwrap_or_default(),
        )
    });
    groups.into_iter().partition(|g| !g.upcoming(today))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn commit_message_has_exact_houritsu_layout_and_only_two_trailers() {
        let info = Arc::new(json!({"law_id": "412-ord-006", "law_num": "平成12年3月28日条例第6号", "law_type": "Ordinance"}));
        let rev = Revision {
            law_id: "412-ord-006".into(),
            law_num: "平成12年3月28日条例第6号".into(),
            law_type: "Ordinance".into(),
            law_info: info,
            rev: json!({
                "law_revision_id": "412-ord-006_20250601_507-ord-008",
                "law_title": "情報公開条例",
                "amendment_law_id": "507-ord-008",
                "amendment_law_num": "令和7年3月25日条例第8号",
                "amendment_law_title": "職員の給与等に関する条例等の一部を改正する条例",
                "amendment_promulgate_date": "2025-03-25",
                "amendment_enforcement_date": "2025-06-01",
            }),
        };
        let (main, upcoming) = plan(vec![rev], "2026-12-06");
        assert_eq!(main.len(), 1);
        assert!(upcoming.is_empty());
        assert_eq!(main[0].author(), "令和7年3月25日条例第8号");
        assert_eq!(
            main[0].message(),
            "職員の給与等に関する条例等の一部を改正する条例 施行\n\n\
             改正法令: 令和7年3月25日条例第8号\n\
             公布日: 2025-03-25\n\
             施行日: 2025-06-01\n\n\
             変更された法令:\n\
             - 情報公開条例（平成12年3月28日条例第6号）\n\n\
             Amendment-Law-Id: 507-ord-008\n\
             Enforced: 2025-06-01\n"
        );
    }
}
