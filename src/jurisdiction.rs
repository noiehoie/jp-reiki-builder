//! Jurisdiction configuration registry (`config/jurisdictions.json`), JIS X 0402 6-digit
//! local government code validation (modulus 11), official source URL validation, and
//! per-jurisdiction data repository asset rendering.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context};
use serde::{Deserialize, Serialize};

pub const BUILTIN_CONFIG_JSON: &str = include_str!("../config/jurisdictions.json");
pub const BUILDER_REPO_URL: &str = "https://github.com/noiehoie/jp-reiki-builder";

const README_EN_TMPL: &str = include_str!("../assets/README.md.tmpl");
const README_JA_TMPL: &str = include_str!("../assets/README.ja.md.tmpl");
const LICENSE_TMPL: &str = include_str!("../assets/LICENSE.tmpl");

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Jurisdiction {
    pub slug: String,
    pub lg_code: String,
    pub name_ja: String,
    pub name_en: String,
    pub adj_en: String,
    pub source_name_ja: String,
    pub gazette_ja: String,
    pub repo: String,
    pub deploy_key_secret: String,
    pub vendor: String,
    pub d1law_base_url: String,
    pub jctcd: String,
    pub official_source_url: String,
    pub title_prefixes: Vec<String>,
    pub full_weekday: u8,
    pub active: bool,
}

/// Public view emitted by `list-jurisdictions --json` (strictly omits `jctcd` and internal endpoints).
#[derive(Clone, Debug, Serialize)]
pub struct PublicJurisdiction<'a> {
    pub slug: &'a str,
    pub lg_code: &'a str,
    pub name_ja: &'a str,
    pub name_en: &'a str,
    pub repo: &'a str,
    pub deploy_key_secret: &'a str,
    pub vendor: &'a str,
    pub official_source_url: &'a str,
    pub full_weekday: u8,
    pub active: bool,
}

impl Jurisdiction {
    pub fn repo_name(&self) -> &str {
        self.repo.rsplit('/').next().unwrap_or(&self.repo)
    }

    pub fn repo_url(&self) -> String {
        format!("https://github.com/{}", self.repo)
    }

    pub fn default_cache_dir(&self) -> PathBuf {
        let base = std::env::var("XDG_CACHE_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache")
            });
        base.join("jp-reiki").join(&self.slug)
    }

    pub fn public_view(&self) -> PublicJurisdiction<'_> {
        PublicJurisdiction {
            slug: &self.slug,
            lg_code: &self.lg_code,
            name_ja: &self.name_ja,
            name_en: &self.name_en,
            repo: &self.repo,
            deploy_key_secret: &self.deploy_key_secret,
            vendor: &self.vendor,
            official_source_url: &self.official_source_url,
            full_weekday: self.full_weekday,
            active: self.active,
        }
    }

    fn apply_template(&self, tmpl: &str) -> String {
        tmpl.replace("{{REPO_NAME}}", self.repo_name())
            .replace("{{REPO_URL}}", &self.repo_url())
            .replace("{{NAME_JA}}", &self.name_ja)
            .replace("{{NAME_EN}}", &self.name_en)
            .replace("{{ADJ_EN}}", &self.adj_en)
            .replace("{{SOURCE_NAME_JA}}", &self.source_name_ja)
            .replace("{{GAZETTE_JA}}", &self.gazette_ja)
            .replace("{{OFFICIAL_SOURCE_URL}}", &self.official_source_url)
            .replace("{{BUILDER_URL}}", BUILDER_REPO_URL)
            .replace("{{SLUG}}", &self.slug)
    }

    pub fn render_readme_en(&self) -> String {
        self.apply_template(README_EN_TMPL)
    }

    pub fn render_readme_ja(&self) -> String {
        self.apply_template(README_JA_TMPL)
    }

    pub fn render_license(&self) -> String {
        self.apply_template(LICENSE_TMPL)
    }
}

/// Validate a 6-digit JIS X 0402 local government code using the Ministry of Internal Affairs
/// modulus-11 check digit rule (weights 6,5,4,3,2; remainder 0 -> 1, remainder 1 -> 0, else 11 - rem).
pub fn validate_lg_code(code: &str) -> anyhow::Result<()> {
    ensure!(
        code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()),
        "lg_code {code:?} must be exactly 6 ASCII digits"
    );
    let digits: Vec<u32> = code.bytes().map(|b| u32::from(b - b'0')).collect();
    let weights = [6u32, 5, 4, 3, 2];
    let sum: u32 = digits[..5]
        .iter()
        .zip(weights)
        .map(|(d, w)| d * w)
        .sum();
    let rem = sum % 11;
    let expected = match rem {
        0 => 1,
        1 => 0,
        r => 11 - r,
    };
    ensure!(
        digits[5] == expected,
        "lg_code {code:?} failed JIS X 0402 modulus-11 check (expected check digit {expected}, got {})",
        digits[5]
    );
    Ok(())
}

/// Validate that `official_source_url` is a public official HTTPS page and never leaks D1-Law
/// vendor URLs or `jctcd` internal database identifiers.
pub fn validate_official_source_url(url: &str, jctcd: &str) -> anyhow::Result<()> {
    ensure!(
        url.starts_with("https://"),
        "official_source_url {url:?} must start with https://"
    );
    let lower = url.to_ascii_lowercase();
    for forbidden in ["d1-law.com", "jctcd", "srmjf01", "srgof01", "srjbf01"] {
        ensure!(
            !lower.contains(forbidden),
            "official_source_url {url:?} must not contain vendor identifier {forbidden:?}"
        );
    }
    if !jctcd.is_empty() {
        ensure!(
            !lower.contains(&jctcd.to_ascii_lowercase()),
            "official_source_url {url:?} must not contain jctcd {jctcd:?}"
        );
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Registry {
    items: Vec<Jurisdiction>,
}

impl Registry {
    pub fn load_default() -> anyhow::Result<Self> {
        Self::from_json_str(BUILTIN_CONFIG_JSON)
    }

    pub fn load(config_path: Option<&Path>) -> anyhow::Result<Self> {
        match config_path {
            Some(path) => {
                let raw = fs::read_to_string(path)
                    .with_context(|| format!("reading jurisdiction config {}", path.display()))?;
                Self::from_json_str(&raw)
            }
            None => Self::load_default(),
        }
    }

    pub fn from_json_str(raw: &str) -> anyhow::Result<Self> {
        let items: Vec<Jurisdiction> =
            serde_json::from_str(raw).context("parsing jurisdictions JSON")?;
        let reg = Registry { items };
        reg.validate()?;
        Ok(reg)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(!self.items.is_empty(), "jurisdictions config must not be empty");
        let mut slugs = HashSet::new();
        let mut lg_codes = HashSet::new();
        let mut repos = HashSet::new();
        let mut secrets = HashSet::new();
        let mut jctcds = HashSet::new();

        for j in &self.items {
            ensure!(
                !j.slug.is_empty()
                    && j.slug
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                "invalid jurisdiction slug {:?}",
                j.slug
            );
            ensure!(slugs.insert(j.slug.as_str()), "duplicate slug {:?}", j.slug);
            validate_lg_code(&j.lg_code)
                .with_context(|| format!("jurisdiction {}", j.slug))?;
            ensure!(
                lg_codes.insert(j.lg_code.as_str()),
                "duplicate lg_code {:?}",
                j.lg_code
            );
            ensure!(!j.name_ja.trim().is_empty(), "empty name_ja for {}", j.slug);
            ensure!(!j.name_en.trim().is_empty(), "empty name_en for {}", j.slug);
            ensure!(!j.adj_en.trim().is_empty(), "empty adj_en for {}", j.slug);
            ensure!(
                !j.source_name_ja.trim().is_empty(),
                "empty source_name_ja for {}",
                j.slug
            );
            ensure!(
                !j.gazette_ja.trim().is_empty(),
                "empty gazette_ja for {}",
                j.slug
            );
            ensure!(
                j.repo.contains('/') && !j.repo.starts_with('/') && !j.repo.ends_with('/'),
                "invalid repo {:?} for {}",
                j.repo,
                j.slug
            );
            ensure!(repos.insert(j.repo.as_str()), "duplicate repo {:?}", j.repo);
            ensure!(
                !j.deploy_key_secret.trim().is_empty(),
                "empty deploy_key_secret for {}",
                j.slug
            );
            ensure!(
                secrets.insert(j.deploy_key_secret.as_str()),
                "duplicate deploy_key_secret {:?}",
                j.deploy_key_secret
            );
            ensure!(
                j.vendor == "d1law-opensearch",
                "unsupported vendor {:?} for {}",
                j.vendor,
                j.slug
            );
            ensure!(
                j.d1law_base_url.starts_with("https://"),
                "d1law_base_url must be https:// for {}",
                j.slug
            );
            ensure!(!j.jctcd.trim().is_empty(), "empty jctcd for {}", j.slug);
            ensure!(
                jctcds.insert(j.jctcd.as_str()),
                "duplicate jctcd {:?}",
                j.jctcd
            );
            validate_official_source_url(&j.official_source_url, &j.jctcd)
                .with_context(|| format!("jurisdiction {}", j.slug))?;
            ensure!(
                !j.title_prefixes.is_empty(),
                "title_prefixes must not be empty for {}",
                j.slug
            );
            ensure!(
                (1..=7).contains(&j.full_weekday),
                "full_weekday must be 1..=7 for {}, got {}",
                j.slug,
                j.full_weekday
            );
        }
        Ok(())
    }

    pub fn all(&self) -> &[Jurisdiction] {
        &self.items
    }

    pub fn active(&self) -> Vec<&Jurisdiction> {
        self.items.iter().filter(|j| j.active).collect()
    }

    pub fn get(&self, slug: &str) -> anyhow::Result<&Jurisdiction> {
        match self.items.iter().find(|j| j.slug == slug) {
            Some(j) => Ok(j),
            None => {
                let known: Vec<&str> = self.items.iter().map(|j| j.slug.as_str()).collect();
                bail!(
                    "unknown jurisdiction {:?}; available: {}",
                    slug,
                    known.join(", ")
                );
            }
        }
    }

    pub fn all_jctcds(&self) -> Vec<String> {
        self.items.iter().map(|j| j.jctcd.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_registry_has_all_14_prefectures_and_valid_codes_and_urls() {
        let reg = Registry::load_default().unwrap();
        assert_eq!(reg.all().len(), 14);

        let expected_codes = [
            ("hokkaido", "010006"),
            ("gunma", "100005"),
            ("saitama", "110001"),
            ("chiba", "120006"),
            ("kanagawa", "140007"),
            ("nagano", "200000"),
            ("gifu", "210005"),
            ("aichi", "230006"),
            ("mie", "240001"),
            ("hyogo", "280003"),
            ("hiroshima", "340006"),
            ("ehime", "380008"),
            ("kochi", "390003"),
            ("okinawa", "470007"),
        ];
        for (slug, code) in expected_codes {
            let j = reg.get(slug).unwrap();
            assert_eq!(j.lg_code, code);
            validate_lg_code(&j.lg_code).unwrap();
            validate_official_source_url(&j.official_source_url, &j.jctcd).unwrap();
            assert!(!j.official_source_url.to_ascii_lowercase().contains("d1-law.com"));
            assert!(!j.official_source_url.contains(&j.jctcd));
        }

        // Only nagano is active initially
        let active: Vec<&str> = reg.active().iter().map(|j| j.slug.as_str()).collect();
        assert_eq!(active, vec!["nagano"]);
    }

    #[test]
    fn lg_code_rejects_bad_check_digit_and_edge_remainders() {
        // rem=0 -> check digit 1 (110001), rem=1 -> check digit 0 (200000)
        validate_lg_code("110001").unwrap();
        validate_lg_code("200000").unwrap();
        assert!(validate_lg_code("200001").is_err());
        assert!(validate_lg_code("110000").is_err());
        assert!(validate_lg_code("280004").is_err());
        assert!(validate_lg_code("20000").is_err());
    }

    #[test]
    fn official_source_url_rejects_d1law_and_jctcd() {
        assert!(validate_official_source_url(
            "https://ops-jg.d1-law.com/opensearch/SrMjF01/init?jctcd=8A8556305A",
            "8A8556305A"
        )
        .is_err());
        assert!(validate_official_source_url(
            "https://example.jp/8A8556305A",
            "8A8556305A"
        )
        .is_err());
        assert!(validate_official_source_url(
            "http://www.pref.nagano.lg.jp/",
            "8A8556305A"
        )
        .is_err());
    }

    #[test]
    fn rendered_templates_have_no_unsubstituted_placeholders_or_hyogo_leak_for_nagano() {
        let reg = Registry::load_default().unwrap();
        let nagano = reg.get("nagano").unwrap();
        for content in [
            nagano.render_readme_en(),
            nagano.render_readme_ja(),
            nagano.render_license(),
        ] {
            assert!(!content.contains("{{"), "unsubstituted placeholder in:\n{content}");
            assert!(!content.contains("兵庫県"), "Hyogo leaked into Nagano asset");
            assert!(!content.to_ascii_lowercase().contains("hyogo"), "hyogo leaked into Nagano asset");
            assert!(!content.to_ascii_lowercase().contains("d1-law.com"), "d1-law.com leaked");
            assert!(!content.contains(&nagano.jctcd), "jctcd leaked");
        }
        let d = tempfile::tempdir().unwrap();
        let readme_en_path = d.path().join("README.md");
        let readme_ja_path = d.path().join("README.ja.md");
        let en = nagano.render_readme_en();
        let ja = nagano.render_readme_ja();
        fs::write(&readme_en_path, &en).unwrap();
        fs::write(&readme_ja_path, &ja).unwrap();
        let linter = crate::lint::Linter::new(crate::lint::CONFIG).unwrap();
        assert_eq!(
            linter
                .check(&readme_en_path.to_string_lossy(), &en)
                .unwrap(),
            Vec::<String>::new()
        );
        assert_eq!(
            linter
                .check(&readme_ja_path.to_string_lossy(), &ja)
                .unwrap(),
            Vec::<String>::new()
        );
    }
}
