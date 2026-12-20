//! Copyright Act of Japan, Article 13 clean-room gate.
//!
//! Strictly forbids D1-Law internal identifiers (`jctcd` including all configured prefectures'
//! codes, `houcd`, `H[1-6]\d{2}90\d{7}`, `ichikey`, `dbase_tag`), book TOCs (`SrMjF01`),
//! D1-Law hostnames and UI chrome (`ops-jg.d1-law.com`, `ods-jg.d1-law.com`, `en3-jg.d1-law.com`),
//! and inline editorial notes (`一部改正〔...〕` etc.) from appearing anywhere in public output.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use anyhow::bail;
use regex::Regex;

use crate::jurisdiction::Registry;

static STATIC_FORBIDDEN_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("d1law_jctcd_key", Regex::new(r"(?i)\bjctcd\b").unwrap()),
        ("d1law_houcd_key", Regex::new(r"(?i)\bhoucd\b").unwrap()),
        (
            "d1law_houcd_val",
            Regex::new(r"\bH[1-6]\d{2}90\d{7}(?:\.\d+)?\b").unwrap(),
        ),
        ("d1law_ichikey", Regex::new(r"(?i)\bichikey\b").unwrap()),
        ("d1law_dbase_tag", Regex::new(r"(?i)\bdbase_tag\b").unwrap()),
        ("d1law_srmjf01_toc", Regex::new(r"SrMjF01|体系目次").unwrap()),
        (
            "d1law_ui_chrome",
            Regex::new(
                r"(?i)d1-law\.com|doViewJobun|linkJbnBySedno|btnlistarea|jbnpaging|searchexclude",
            )
            .unwrap(),
        ),
        (
            "d1law_inline_editorial_note",
            Regex::new(
                r"(?m)^(?:一部改正|追加|全部改正|削る|見出改正|見出追加|見出削る|項移動|条移動|題名改正|章名改正|節名改正|款名改正|目名改正)〔.+〕$",
            )
            .unwrap(),
        ),
    ]
});

/// Clean-room checker holding all forbidden D1-Law `jctcd` codes dynamically loaded from
/// the built-in and active jurisdiction registry.
#[derive(Clone, Debug)]
pub struct CleanroomChecker {
    jctcd_val_re: Option<Regex>,
}

impl CleanroomChecker {
    pub fn from_jctcds<I, S>(jctcds: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut unique: BTreeSet<String> = BTreeSet::new();
        if let Ok(default_reg) = Registry::load_default() {
            for code in default_reg.all_jctcds() {
                if !code.trim().is_empty() {
                    unique.insert(code);
                }
            }
        }
        for code in jctcds {
            let trimmed = code.as_ref().trim();
            if !trimmed.is_empty() {
                unique.insert(trimmed.to_string());
            }
        }
        let jctcd_val_re = if unique.is_empty() {
            None
        } else {
            let alt: Vec<String> = unique.into_iter().map(|c| regex::escape(&c)).collect();
            Some(Regex::new(&format!("(?i){}", alt.join("|"))).unwrap())
        };
        CleanroomChecker { jctcd_val_re }
    }

    pub fn from_registry(registry: &Registry) -> Self {
        Self::from_jctcds(registry.all_jctcds())
    }

    /// Check a single public file's content for Copyright Act Art. 13 clean-room violations.
    pub fn check_content(&self, path: &str, text: &str) -> anyhow::Result<()> {
        if let Some(re) = &self.jctcd_val_re {
            if let Some(m) = re.find(text) {
                bail!(
                    "clean-room violation [d1law_jctcd_val] in {path}: matched {:?}",
                    m.as_str()
                );
            }
        }
        for (name, re) in STATIC_FORBIDDEN_PATTERNS.iter() {
            if let Some(m) = re.find(text) {
                bail!(
                    "clean-room violation [{name}] in {path}: matched {:?}",
                    m.as_str()
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_statute_passes() {
        let reg = Registry::load_default().unwrap();
        let checker = CleanroomChecker::from_registry(&reg);
        let md = "---\nlaw_id: \"412-ord-006\"\nsource: \"https://www.pref.nagano.lg.jp/koho/mokuteki/jyoureikenpou.html\"\n---\n\n# 情報公開条例\n\n## 第１条（目的）\n\n本文。\n";
        checker
            .check_content("laws/ordinance/412/412-ord-006.md", md)
            .unwrap();
    }

    #[test]
    fn detects_all_14_jctcds_and_forbidden_d1law_leaks() {
        let reg = Registry::load_default().unwrap();
        let checker = CleanroomChecker::from_registry(&reg);

        for j in reg.all() {
            assert!(
                checker.check_content("x.md", &j.jctcd).is_err(),
                "expected violation for {} jctcd {}",
                j.slug,
                j.jctcd
            );
        }

        for bad in [
            "jctcd=8A8556305A",
            "houcd: H412901010006",
            "H412901010006",
            "ichikey=123",
            "dbase_tag",
            "SrMjF01",
            "体系目次",
            "https://ops-jg.d1-law.com/opensearch",
            "https://ods-jg.d1-law.com/opensearch",
            "https://other.d1-law.com/example",
            "一部改正〔令和7年条例第8号〕",
        ] {
            assert!(
                checker.check_content("x.md", bad).is_err(),
                "expected violation for {bad:?}"
            );
        }
    }

    #[test]
    fn detects_custom_jctcd_from_external_config() {
        let checker = CleanroomChecker::from_jctcds(["CUSTOMJCT99"]);
        assert!(checker.check_content("x.md", "CUSTOMJCT99").is_err());
    }
}
