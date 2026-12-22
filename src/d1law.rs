//! Polite HTTP client for D1-Law OpenSearch prefectural law servers.
//!
//! Uses ONLY `SrGoF01` (alphabetical listing), `SrJbF01` (law text & `#leftpanel-tabcontent2`
//! enforcement generations), and `SrJbF21` (chronological amendment history). Never accesses
//! book classification TOC (`SrMjF01`).

use std::collections::{BTreeMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure};
use regex::Regex;
use reqwest::blocking::Client as HttpClient;
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};

use crate::jurisdiction::Jurisdiction;
use crate::law::{
    normalize_ascii_digits, parse_japanese_date, DEFAULT_USER_AGENT, MIN_REQUEST_DELAY_SECS,
};

static DO_VIEW_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"doViewJobun\(\s*'([^']+)'\s*,\s*'([^']+)'").unwrap());
static TOTAL_COUNT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"該当例規：\s*(\d+)\s*件").unwrap());
static EFFECTIVE_DATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"((?:明治|大正|昭和|平成|令和)\s*(?:元|\d+)\s*年\s*\d+\s*月\s*\d+\s*日)\s*時点で有効な例規")
        .unwrap()
});
static LAST_AMENDED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"最終改正[：:]\s*([^\s<]+)").unwrap());
static ENACTED_HEADER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"制定[：:]\s*([^\s<]+)").unwrap());
static SEDNO_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"var\s+jbnSedno4Gen\s*=\s*"(\d+)""#).unwrap());
static SEDEDA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"var\s+jbnSededa4Gen\s*=\s*"(\d+)""#).unwrap());
static TITLE_PROM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?P<title>.+?)\s*（(?P<prom>[^（）]+)）\s*$").unwrap());
static LINK_SEDNO_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"linkJbnBySedno\(\s*'[^']+'\s*,\s*'([^']+)'\s*,\s*'(\d+)'\s*,\s*'(\d+)'").unwrap()
});
static UNDETERMINED_HINT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"施行の日|定める日|効力を生ずる日|起算して").unwrap());
static HIST_TITLE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"〔([^〕]+)〕").unwrap());
static HIST_PROM_SUFFIX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*公布\s*$").unwrap());
static LEADING_SEQ_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+\s*").unwrap());

static SEL_TR: LazyLock<Selector> = LazyLock::new(|| Selector::parse("tr").unwrap());
static SEL_TD: LazyLock<Selector> = LazyLock::new(|| Selector::parse("td").unwrap());
static SEL_A: LazyLock<Selector> = LazyLock::new(|| Selector::parse("a[onclick]").unwrap());
static SEL_TAB2: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("#leftpanel-tabcontent2").unwrap());
static SEL_MAINJOU: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div#mainjou").unwrap());
static SEL_PAGE_BOTTOM_A: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("div#pageBottom a").unwrap());
static SEL_FORM: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("form#SrJbF01Form").unwrap());
static SEL_INPUT_SELECT: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("input, select").unwrap());
static SEL_OPTION: LazyLock<Selector> = LazyLock::new(|| Selector::parse("option").unwrap());

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub seq: u32,
    pub title: String,
    pub promulgation_text: String,
    pub last_amended_date_text: String,
    pub unforced_flag: String,
    /// Transient fetch identifier only; never written to public files.
    pub houcd: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Catalog {
    pub effective_as_of: Option<String>,
    pub expected_total: usize,
    pub fetched_total: usize,
    pub entries: Vec<CatalogEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnforcementGen {
    pub sedno: String,
    pub sededa: String,
    pub is_current: bool,
    pub is_repeal: bool,
    pub enforced_date: Option<String>,
    pub enforcement_comment: Option<String>,
    pub enforced_label: String,
    pub amending_law_num: String,
    pub amending_promulgated_date: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LawBundle {
    pub enacted_header: String,
    pub last_amended_header: String,
    pub sedno: String,
    pub sededa: String,
    pub is_paginated: bool,
    pub enforcement_generations: Vec<EnforcementGen>,
    pub mainjou_html: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AmendmentHistoryRow {
    pub seq: u32,
    pub law_number_text: String,
    pub promulgated_date: Option<String>,
    pub amending_title: String,
    pub is_promulgation: bool,
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_catalog_page(html: &str) -> (Vec<CatalogEntry>, Option<usize>, Option<String>) {
    let doc = Html::parse_document(html);
    let full_text = normalize_ascii_digits(&collapse_ws(
        &doc.root_element().text().collect::<Vec<_>>().join(" "),
    ));
    let total = TOTAL_COUNT_RE
        .captures(&full_text)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse().ok());
    let eff = EFFECTIVE_DATE_RE
        .captures(&full_text)
        .and_then(|c| c.get(1))
        .and_then(|m| parse_japanese_date(m.as_str()));

    let mut entries = Vec::new();
    for tr in doc.select(&SEL_TR) {
        let Some(a) = tr.select(&SEL_A).find(|el| {
            el.value()
                .attr("onclick")
                .is_some_and(|oc| DO_VIEW_RE.is_match(oc))
        }) else {
            continue;
        };
        let onclick = a.value().attr("onclick").unwrap_or("");
        let Some(caps) = DO_VIEW_RE.captures(onclick) else {
            continue;
        };
        let houcd = caps.get(2).map_or("", |m| m.as_str()).to_string();

        let tds: Vec<_> = tr.select(&SEL_TD).collect();
        let (seq, title_cell_text, last_amended_text, unforced) = if tds.len() >= 5 {
            let seq_s = normalize_ascii_digits(&collapse_ws(
                &tds[1].text().collect::<Vec<_>>().join(""),
            ));
            let seq = seq_s.trim().parse().unwrap_or(0);
            let tc = collapse_ws(&tds[2].text().collect::<Vec<_>>().join(" "));
            let la = normalize_ascii_digits(&collapse_ws(
                &tds[3].text().collect::<Vec<_>>().join(" "),
            ));
            let uf = collapse_ws(&tds[4].text().collect::<Vec<_>>().join(" "));
            (seq, tc, la, uf)
        } else {
            (
                0,
                collapse_ws(&a.text().collect::<Vec<_>>().join(" ")),
                String::new(),
                String::new(),
            )
        };

        let mut title = collapse_ws(&a.text().collect::<Vec<_>>().join(" "));
        let mut prom_text = String::new();
        if let Some(tm) = TITLE_PROM_RE.captures(&title_cell_text) {
            title = tm.name("title").map_or("", |m| m.as_str()).trim().to_string();
            prom_text = normalize_ascii_digits(tm.name("prom").map_or("", |m| m.as_str()).trim());
        }

        entries.push(CatalogEntry {
            seq,
            title,
            promulgation_text: prom_text,
            last_amended_date_text: last_amended_text,
            unforced_flag: unforced,
            houcd,
        });
    }
    (entries, total, eff)
}

pub fn parse_enforcement_history_from_srjbf01(html: &str) -> Vec<EnforcementGen> {
    let doc = Html::parse_document(html);
    let cur_sedno = SEDNO_RE
        .captures(html)
        .and_then(|c| c.get(1))
        .map_or("", |m| m.as_str());
    let cur_sededa = SEDEDA_RE
        .captures(html)
        .and_then(|c| c.get(1))
        .map_or("", |m| m.as_str());

    let Some(tab2) = doc.select(&SEL_TAB2).next() else {
        return vec![];
    };
    let mut gens = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for tr in tab2.select(&SEL_TR) {
        let Some(a) = tr.select(&SEL_A).find(|el| {
            el.value()
                .attr("onclick")
                .is_some_and(|oc| LINK_SEDNO_RE.is_match(oc))
        }) else {
            continue;
        };
        let onclick = a.value().attr("onclick").unwrap_or("");
        let Some(caps) = LINK_SEDNO_RE.captures(onclick) else {
            continue;
        };
        let sno = caps.get(2).map_or("", |m| m.as_str()).to_string();
        let seda = caps.get(3).map_or("", |m| m.as_str()).to_string();
        if !seen.insert((sno.clone(), seda.clone())) {
            continue;
        }

        let enforced_label = normalize_ascii_digits(&collapse_ws(
            &a.text().collect::<Vec<_>>().join(" "),
        ));
        let tds: Vec<_> = tr.select(&SEL_TD).collect();
        let row_text = normalize_ascii_digits(&collapse_ws(
            &tr.text().collect::<Vec<_>>().join(" "),
        ));
        let mut amending_law_num = if tds.len() >= 3 {
            let last = normalize_ascii_digits(&collapse_ws(
                &tds[tds.len() - 1].text().collect::<Vec<_>>().join(" "),
            ));
            if last == enforced_label {
                String::new()
            } else {
                last
            }
        } else {
            String::new()
        };
        if amending_law_num.is_empty() {
            let rem = row_text.replace(&enforced_label, "");
            amending_law_num = LEADING_SEQ_RE.replace(rem.trim(), "").trim().to_string();
        }

        let is_repeal = enforced_label.contains("廃止");
        let is_undetermined_hint = UNDETERMINED_HINT_RE.is_match(&enforced_label);
        let parsed_date = if is_undetermined_hint {
            None
        } else {
            parse_japanese_date(&enforced_label)
        };
        let is_undetermined = is_undetermined_hint || parsed_date.is_none();

        let amending_prom = parse_japanese_date(&amending_law_num);
        gens.push(EnforcementGen {
            is_current: sno == cur_sedno && seda == cur_sededa,
            sedno: sno,
            sededa: seda,
            is_repeal,
            enforced_date: if is_undetermined {
                Some("undetermined".to_string())
            } else {
                parsed_date
            },
            enforcement_comment: if is_undetermined {
                Some(enforced_label.clone())
            } else {
                None
            },
            enforced_label,
            amending_law_num,
            amending_promulgated_date: amending_prom,
        });
    }
    gens
}

pub fn parse_amendment_history_html(html: &str) -> Vec<AmendmentHistoryRow> {
    let doc = Html::parse_document(html);
    let mut rows = Vec::new();
    for tr in doc.select(&SEL_TR) {
        let tds: Vec<String> = tr
            .select(&SEL_TD)
            .map(|td| {
                normalize_ascii_digits(&collapse_ws(&td.text().collect::<Vec<_>>().join(" ")))
            })
            .collect();
        if tds.len() < 2 {
            continue;
        }
        let Ok(seq) = tds[0].trim().parse::<u32>() else {
            continue;
        };
        let cell = &tds[1];
        let is_prom = seq == 1 && cell.contains("公布");
        let amending_title = HIST_TITLE_RE
            .captures(cell)
            .and_then(|c| c.get(1))
            .map_or(String::new(), |m| m.as_str().trim().to_string());
        let without_title = HIST_TITLE_RE.replace_all(cell, "");
        let law_number_text = HIST_PROM_SUFFIX_RE
            .replace(without_title.trim(), "")
            .trim()
            .to_string();
        let promulgated_date = parse_japanese_date(&law_number_text);
        rows.push(AmendmentHistoryRow {
            seq,
            law_number_text,
            promulgated_date,
            amending_title,
            is_promulgation: is_prom,
        });
    }
    rows.sort_by_key(|r| r.seq);
    rows
}

pub struct D1LawClient {
    http: HttpClient,
    base_url: String,
    jctcd: String,
    delay: Duration,
    last_req: Mutex<Option<Instant>>,
    session_ready: Mutex<bool>,
}

impl D1LawClient {
    pub fn for_jurisdiction(jurisdiction: &Jurisdiction, delay_secs: f64) -> anyhow::Result<Self> {
        Self::new(&jurisdiction.d1law_base_url, &jurisdiction.jctcd, delay_secs)
    }

    pub fn new(base_url: &str, jctcd: &str, delay_secs: f64) -> anyhow::Result<Self> {
        ensure!(
            delay_secs >= MIN_REQUEST_DELAY_SECS,
            "delay must be >= {MIN_REQUEST_DELAY_SECS}s for polite crawling"
        );
        ensure!(!base_url.trim().is_empty(), "d1law_base_url must not be empty");
        ensure!(!jctcd.trim().is_empty(), "jctcd must not be empty");
        let http = HttpClient::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .cookie_store(true)
            .timeout(Duration::from_secs(45))
            .build()?;
        Ok(D1LawClient {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            jctcd: jctcd.to_string(),
            delay: Duration::from_secs_f64(delay_secs),
            last_req: Mutex::new(None),
            session_ready: Mutex::new(false),
        })
    }

    fn sleep_politely(&self) {
        let mut guard = self.last_req.lock().unwrap();
        if let Some(prev) = *guard {
            let elapsed = prev.elapsed();
            if elapsed < self.delay {
                std::thread::sleep(self.delay - elapsed);
            }
        }
        *guard = Some(Instant::now());
    }

    fn get_text(&self, path: &str, params: &[(&str, &str)]) -> anyhow::Result<String> {
        let url = format!("{}{}", self.base_url, path);
        let mut last_err = None;
        for attempt in 0..4 {
            self.sleep_politely();
            match self.http.get(&url).query(params).send() {
                Ok(resp) if resp.status().is_success() => match resp.text() {
                    Ok(body) => return Ok(body),
                    Err(e) => {
                        last_err = Some(e.into());
                    }
                },
                Ok(resp) => {
                    last_err = Some(anyhow!("HTTP {} for GET {url}", resp.status()));
                }
                Err(e) => {
                    last_err = Some(e.into());
                }
            }
            std::thread::sleep(Duration::from_secs((2 * (attempt + 1)).min(8)));
        }
        Err(last_err.unwrap_or_else(|| anyhow!("GET {url} failed")))
    }

    fn post_form_text(
        &self,
        path: &str,
        form: &[(String, String)],
        xhr: bool,
    ) -> anyhow::Result<String> {
        let url = format!("{}{}", self.base_url, path);
        let mut last_err = None;
        for attempt in 0..4 {
            self.sleep_politely();
            let mut req = self.http.post(&url).form(form);
            if xhr {
                req = req
                    .header("Accept", "application/json, text/javascript, */*; q=0.01")
                    .header("X-Requested-With", "XMLHttpRequest");
            }
            match req.send() {
                Ok(resp) if resp.status().is_success() => match resp.text() {
                    Ok(body) => return Ok(body),
                    Err(e) => {
                        last_err = Some(e.into());
                    }
                },
                Ok(resp) => {
                    last_err = Some(anyhow!("HTTP {} for POST {url}", resp.status()));
                }
                Err(e) => {
                    last_err = Some(e.into());
                }
            }
            std::thread::sleep(Duration::from_secs((2 * (attempt + 1)).min(8)));
        }
        Err(last_err.unwrap_or_else(|| anyhow!("POST {url} failed")))
    }

    pub fn ensure_session(&self) -> anyhow::Result<()> {
        let ready = self.session_ready.lock().unwrap();
        if *ready {
            return Ok(());
        }
        drop(ready);
        self.get_text("/", &[("jctcd", &self.jctcd)])?;
        *self.session_ready.lock().unwrap() = true;
        Ok(())
    }

    fn reset_session(&self) -> anyhow::Result<()> {
        *self.session_ready.lock().unwrap() = false;
        self.ensure_session()
    }

    pub fn fetch_catalog(&self) -> anyhow::Result<Catalog> {
        self.ensure_session()?;
        self.get_text("/SrGoF01/init", &[])?;
        let r0 = self.post_form_text("/SrGoF01/preSearch", &[], false)?;
        let (first_entries, total_opt, effective_as_of) = parse_catalog_page(&r0);
        let total = total_opt.ok_or_else(|| anyhow!("failed to parse D1-Law catalog total"))?;
        ensure!(
            !first_entries.is_empty(),
            "empty D1-Law preSearch catalog page"
        );
        let page_size = first_entries.len();
        let mut by_houcd: BTreeMap<String, CatalogEntry> = BTreeMap::new();
        for e in first_entries {
            by_houcd.insert(e.houcd.clone(), e);
        }
        let mut offset = page_size;
        while offset < total {
            let form = vec![("offset".to_string(), offset.to_string())];
            let mut rp = self.post_form_text("/SrGoF01/paging", &form, false)?;
            let (mut page_entries, _, _) = parse_catalog_page(&rp);
            if page_entries.is_empty() {
                self.reset_session()?;
                self.get_text("/SrGoF01/init", &[])?;
                self.post_form_text("/SrGoF01/preSearch", &[], false)?;
                rp = self.post_form_text("/SrGoF01/paging", &form, false)?;
                (page_entries, _, _) = parse_catalog_page(&rp);
            }
            for e in page_entries {
                by_houcd.insert(e.houcd.clone(), e);
            }
            offset += page_size;
        }
        let mut entries: Vec<CatalogEntry> = by_houcd.into_values().collect();
        entries.sort_by(|a, b| a.seq.cmp(&b.seq).then_with(|| a.houcd.cmp(&b.houcd)));
        Ok(Catalog {
            effective_as_of,
            expected_total: total,
            fetched_total: entries.len(),
            entries,
        })
    }

    pub fn fetch_law_bundle(
        &self,
        houcd: &str,
        sedno: Option<&str>,
        sededa: Option<&str>,
    ) -> anyhow::Result<LawBundle> {
        self.ensure_session()?;
        let is_future = sedno.is_some() && sededa.is_some();
        let mut params: Vec<(&str, &str)> = vec![("jctcd", &self.jctcd), ("houcd", houcd)];
        if let (Some(sn), Some(se)) = (sedno, sededa) {
            params.push(("sedno", sn));
            params.push(("sededa", se));
            params.push(("jbnJitenEnumId", "sedno"));
        }

        let mut html = self.get_text("/SrJbF01/init", &params)?;
        let mut doc = Html::parse_document(&html);
        if doc.select(&SEL_MAINJOU).next().is_none() {
            if html.contains("システムエラー") && is_future {
                bail!(
                    "D1-Law returned システムエラー for {houcd} (sedno={sedno:?}, sededa={sededa:?}); \
                     D1-Law only serves current and promulgated future revisions"
                );
            }
            self.reset_session()?;
            html = self.get_text("/SrJbF01/init", &params)?;
            doc = Html::parse_document(&html);
            if doc.select(&SEL_MAINJOU).next().is_none() {
                bail!("missing #mainjou in SrJbF01 response for {houcd}");
            }
        }

        let mainjou = doc.select(&SEL_MAINJOU).next().unwrap();
        let header_raw: String = doc
            .root_element()
            .text()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(1500)
            .collect();
        let header_text = normalize_ascii_digits(&collapse_ws(&header_raw));
        let last_amended_header = LAST_AMENDED_RE
            .captures(&header_text)
            .and_then(|c| c.get(1))
            .map_or(String::new(), |m| m.as_str().to_string());
        let enacted_header = ENACTED_HEADER_RE
            .captures(&header_text)
            .and_then(|c| c.get(1))
            .map_or(String::new(), |m| m.as_str().to_string());
        let parsed_sedno = SEDNO_RE
            .captures(&html)
            .and_then(|c| c.get(1))
            .map_or("1", |m| m.as_str())
            .to_string();
        let parsed_sededa = SEDEDA_RE
            .captures(&html)
            .and_then(|c| c.get(1))
            .map_or("1", |m| m.as_str())
            .to_string();
        let enforcement_generations = parse_enforcement_history_from_srjbf01(&html);

        let is_paginated = mainjou.select(&SEL_PAGE_BOTTOM_A).next().is_some();
        let mainjou_html = if is_paginated {
            let form = doc
                .select(&SEL_FORM)
                .next()
                .ok_or_else(|| anyhow!("missing SrJbF01Form for paginated law {houcd}"))?;
            let mut form_data: BTreeMap<String, String> = BTreeMap::new();
            for el in form.select(&SEL_INPUT_SELECT) {
                let Some(name) = el.value().attr("name") else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                let tag = el.value().name();
                if tag == "input" {
                    let typ = el.value().attr("type").unwrap_or("");
                    if (typ == "checkbox" || typ == "radio") && el.value().attr("checked").is_none()
                    {
                        continue;
                    }
                    form_data.insert(
                        name.to_string(),
                        el.value().attr("value").unwrap_or("").to_string(),
                    );
                } else if tag == "select" {
                    let val = el
                        .select(&SEL_OPTION)
                        .find(|o| o.value().attr("selected").is_some())
                        .or_else(|| el.select(&SEL_OPTION).next())
                        .and_then(|o| o.value().attr("value"))
                        .unwrap_or("");
                    form_data.insert(name.to_string(), val.to_string());
                }
            }
            form_data.insert("srJbJbnPage.viewAll".to_string(), "true".to_string());
            let pairs: Vec<(String, String)> = form_data.into_iter().collect();
            let raw_json = self.post_form_text("/SrJbF01/reloadJbn", &pairs, true)?;
            serde_json::from_str::<String>(&raw_json)?
        } else {
            mainjou.html()
        };

        Ok(LawBundle {
            enacted_header,
            last_amended_header,
            sedno: if is_future {
                sedno.unwrap_or("1").to_string()
            } else {
                parsed_sedno
            },
            sededa: if is_future {
                sededa.unwrap_or("1").to_string()
            } else {
                parsed_sededa
            },
            is_paginated,
            enforcement_generations,
            mainjou_html,
        })
    }

    pub fn fetch_amendment_history(
        &self,
        houcd: &str,
        sedno: &str,
        sededa: &str,
    ) -> anyhow::Result<Vec<AmendmentHistoryRow>> {
        self.ensure_session()?;
        let params = [
            ("houcd", houcd),
            ("sedno", sedno),
            ("sededa", sededa),
            ("jbnJitenEnumId", "kijunbi"),
            ("sedno4Gen", sedno),
            ("sededa4Gen", sededa),
            ("jctcd", &self.jctcd),
            ("taflg", "0"),
            ("csFlg", "0"),
            ("foFlg", "0"),
        ];
        let mut html = self.get_text("/SrJbF21/init", &params)?;
        let mut rows = parse_amendment_history_html(&html);
        if rows.is_empty() && html.contains("システムエラー") {
            self.reset_session()?;
            self.get_text("/SrJbF01/init", &[("jctcd", &self.jctcd), ("houcd", houcd)])?;
            html = self.get_text("/SrJbF21/init", &params)?;
            rows = parse_amendment_history_html(&html);
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn spawn_flaky_body_server(expected_body: &'static str) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_bg = Arc::clone(&calls);
        std::thread::spawn(move || {
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let idx = calls_bg.fetch_add(1, Ordering::SeqCst);
                if idx == 0 {
                    // Send HTTP 200 headers promising a longer body, then stall past client timeout.
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 100\r\nConnection: close\r\n\r\npart",
                    );
                    let _ = stream.flush();
                    std::thread::sleep(Duration::from_millis(1200));
                } else {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        expected_body.len(),
                        expected_body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            }
        });
        (format!("http://{addr}"), calls)
    }

    fn test_client(base_url: String) -> D1LawClient {
        D1LawClient {
            http: HttpClient::builder()
                .timeout(Duration::from_millis(500))
                .build()
                .unwrap(),
            base_url,
            jctcd: "TEST".to_string(),
            delay: Duration::from_millis(0),
            last_req: Mutex::new(None),
            session_ready: Mutex::new(true),
        }
    }

    #[test]
    fn get_text_retries_on_response_body_timeout() {
        let (base_url, calls) = spawn_flaky_body_server("ok-get");
        let client = test_client(base_url);
        let body = client.get_text("/test", &[]).unwrap();
        assert_eq!(body, "ok-get");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn post_form_text_retries_on_response_body_timeout() {
        let (base_url, calls) = spawn_flaky_body_server("ok-post");
        let client = test_client(base_url);
        let body = client
            .post_form_text("/test", &[("k".to_string(), "v".to_string())], false)
            .unwrap();
        assert_eq!(body, "ok-post");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
