//! Incremental and `--full` fetcher for D1-Law OpenSearch prefectural databases,
//! mirroring `Kohei-Wada/houritsu-builder/src/fetch.rs`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::cache::Cache;
use crate::d1law::{
    AmendmentHistoryRow, Catalog, CatalogEntry, D1LawClient, EnforcementGen, LawBundle,
};
use crate::jurisdiction::Jurisdiction;
use crate::law::{
    assign_unique_law_ids, clean_room_law_id_for_num, clean_title, make_revision_id,
    normalize_ascii_digits, parse_japanese_date, parse_promulgation, ParsedPromulgation,
    UNDETERMINED_DATE,
};
use crate::render::extract_enforced_date_from_suppl;

pub fn today_jst() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    jst(secs)[..10].to_string()
}

/// A Unix time as ISO-8601 in JST, e.g. `2026-12-06T04:00:00+09:00`.
pub fn jst(unix: i64) -> String {
    let secs = unix + 9 * 3600;
    let z = secs.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let s = secs.rem_euclid(86400);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}+09:00",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

pub fn now_jst() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    jst(secs)
}

/// Assign deterministic clean-room `law_id`s to every entry in `catalog`, keyed by `houcd`.
pub fn assign_catalog_law_ids(
    entries: &[CatalogEntry],
    jurisdiction: &Jurisdiction,
) -> HashMap<String, (String, ParsedPromulgation)> {
    let mut records = Vec::with_capacity(entries.len());
    let mut key_to_houcd = HashMap::with_capacity(entries.len());
    let mut key_to_parsed = HashMap::with_capacity(entries.len());
    for e in entries {
        let parsed = parse_promulgation(
            &e.promulgation_text,
            &jurisdiction.title_prefixes,
            &jurisdiction.name_ja,
        );
        let sk = format!("{}\t{}\t{:06}", clean_title(&e.title), parsed.raw, e.seq);
        key_to_houcd.insert(sk.clone(), e.houcd.clone());
        key_to_parsed.insert(sk.clone(), parsed.clone());
        records.push((sk, parsed));
    }
    let assigned = assign_unique_law_ids(&records);
    let mut out = HashMap::with_capacity(entries.len());
    for (sk, law_id) in assigned {
        if let (Some(houcd), Some(parsed)) = (key_to_houcd.remove(&sk), key_to_parsed.remove(&sk)) {
            out.insert(houcd, (law_id, parsed));
        }
    }
    out
}

fn find_amending_title_in_srjbf21(
    rows: &[AmendmentHistoryRow],
    amend_num: &str,
    amend_prom: Option<&str>,
    jurisdiction: &Jurisdiction,
) -> Option<String> {
    let norm_target = normalize_ascii_digits(amend_num)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>();
    for row in rows.iter().rev() {
        if row.amending_title.is_empty() {
            continue;
        }
        let norm_row: String = normalize_ascii_digits(&row.law_number_text)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if !norm_target.is_empty() && norm_row == norm_target {
            return Some(row.amending_title.clone());
        }
    }
    let target_id = clean_room_law_id_for_num(
        amend_num,
        "",
        &jurisdiction.title_prefixes,
        &jurisdiction.name_ja,
    );
    if !target_id.is_empty() {
        for row in rows.iter().rev() {
            if row.amending_title.is_empty() {
                continue;
            }
            let row_id = clean_room_law_id_for_num(
                &row.law_number_text,
                "",
                &jurisdiction.title_prefixes,
                &jurisdiction.name_ja,
            );
            if row_id == target_id
                && (amend_prom.is_none() || row.promulgated_date.as_deref() == amend_prom)
            {
                return Some(row.amending_title.clone());
            }
        }
    }
    None
}

/// Resolve current enforcement date from `#leftpanel-tabcontent2` (`施行` rows only, excluding
/// D1-Law's snapshot label `状態`), falling back to the final `附則` heading in `#mainjou`,
/// and finally to the promulgated/enacted date.
pub fn resolve_current_enforced_date(
    bundle: &LawBundle,
    promulgated_date: Option<&str>,
) -> (Option<String>, &'static str) {
    for g in &bundle.enforcement_generations {
        if g.is_current && !g.is_repeal && g.enforced_label.contains("施行") {
            if let Some(d) = g.enforced_date.as_deref() {
                if d != "undetermined" && d.len() == 10 {
                    return (Some(d.to_string()), "tabcontent2");
                }
            }
        }
    }
    if let Some(d) = extract_enforced_date_from_suppl(&bundle.mainjou_html, promulgated_date) {
        return (Some(d), "suppl");
    }
    (promulgated_date.map(str::to_string), "promulgated")
}

/// Build the `houritsu`-shaped revision JSON for the current enforced revision of a law.
#[allow(clippy::too_many_arguments)]
pub fn build_current_revision(
    jurisdiction: &Jurisdiction,
    law_id: &str,
    parsed: &ParsedPromulgation,
    title: &str,
    last_amended_date_text: &str,
    bundle: &LawBundle,
    srjbf21: &[AmendmentHistoryRow],
    updated: &str,
) -> (Value, &'static str) {
    let cleaned_title = clean_title(title);
    let last_am_header = normalize_ascii_digits(&bundle.last_amended_header)
        .trim()
        .to_string();
    let last_srjbf21_am = srjbf21.iter().rev().find(|r| !r.is_promulgation);

    let am_num_opt = if !last_am_header.is_empty() {
        Some(last_am_header)
    } else if !last_amended_date_text.trim().is_empty() {
        last_srjbf21_am
            .map(|r| r.law_number_text.clone())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let (am_law_id, am_law_num, am_title, am_prom, enforced, source_tag) =
        if let Some(am_num) = am_num_opt {
            let am_id = clean_room_law_id_for_num(
                &am_num,
                law_id,
                &jurisdiction.title_prefixes,
                &jurisdiction.name_ja,
            );
            let am_prom = parse_japanese_date(&am_num)
                .or_else(|| parse_japanese_date(last_amended_date_text))
                .or_else(|| parsed.enacted_date.clone());
            let am_title =
                find_amending_title_in_srjbf21(srjbf21, &am_num, am_prom.as_deref(), jurisdiction);
            let (enf, src) = resolve_current_enforced_date(bundle, am_prom.as_deref());
            (Some(am_id), Some(am_num), am_title, am_prom, enf, src)
        } else {
            let enacted = parsed.enacted_date.clone();
            let (enf, src) = resolve_current_enforced_date(bundle, enacted.as_deref());
            (None, None, None, enacted, enf, src)
        };

    let rid = make_revision_id(
        law_id,
        enforced.as_deref().or(am_prom.as_deref()),
        am_law_id.as_deref(),
        None,
    );

    let rev = json!({
        "law_revision_id": rid,
        "law_title": cleaned_title,
        "law_title_kana": Value::Null,
        "abbrev": Value::Null,
        "law_type": parsed.law_type,
        "category": Value::Null,
        "amendment_law_id": am_law_id,
        "amendment_law_num": am_law_num,
        "amendment_law_title": am_title,
        "amendment_promulgate_date": am_prom,
        "amendment_enforcement_date": enforced,
        "amendment_enforcement_comment": Value::Null,
        "repeal_status": "None",
        "current_revision_status": "CurrentEnforced",
        "updated": updated,
        "sedno": bundle.sedno,
        "sededa": bundle.sededa,
    });
    (rev, source_tag)
}

/// Build the `houritsu`-shaped revision JSON for a promulgated future (`upcoming`) generation.
#[allow(clippy::too_many_arguments)]
pub fn build_future_revision(
    jurisdiction: &Jurisdiction,
    law_id: &str,
    parsed: &ParsedPromulgation,
    title: &str,
    gen: &EnforcementGen,
    srjbf21: &[AmendmentHistoryRow],
    updated: &str,
    disambiguator: Option<usize>,
) -> Value {
    let cleaned_title = clean_title(title);
    let is_undetermined = gen.enforced_date.as_deref() == Some("undetermined")
        || gen.enforced_date.is_none();
    let enforced_val = if is_undetermined {
        UNDETERMINED_DATE.to_string()
    } else {
        gen.enforced_date
            .clone()
            .unwrap_or_else(|| UNDETERMINED_DATE.to_string())
    };
    let am_num = if gen.amending_law_num.trim().is_empty() {
        parsed.canonical_law_number.clone()
    } else {
        gen.amending_law_num.trim().to_string()
    };
    let am_prom = gen
        .amending_promulgated_date
        .clone()
        .or_else(|| parse_japanese_date(&am_num))
        .or_else(|| parsed.enacted_date.clone());
    let am_id = clean_room_law_id_for_num(
        &am_num,
        law_id,
        &jurisdiction.title_prefixes,
        &jurisdiction.name_ja,
    );
    let am_title =
        find_amending_title_in_srjbf21(srjbf21, &am_num, am_prom.as_deref(), jurisdiction);
    let rid = make_revision_id(
        law_id,
        Some(if is_undetermined {
            "undetermined"
        } else {
            enforced_val.as_str()
        }),
        Some(&am_id),
        disambiguator,
    );

    json!({
        "law_revision_id": rid,
        "law_title": cleaned_title,
        "law_title_kana": Value::Null,
        "abbrev": Value::Null,
        "law_type": parsed.law_type,
        "category": Value::Null,
        "amendment_law_id": am_id,
        "amendment_law_num": am_num,
        "amendment_law_title": am_title,
        "amendment_promulgate_date": am_prom,
        "amendment_enforcement_date": enforced_val,
        "amendment_enforcement_comment": gen.enforcement_comment,
        "repeal_status": if gen.is_repeal { "Repeal" } else { "None" },
        "current_revision_status": if gen.is_repeal { "Repeal" } else { "UnEnforced" },
        "updated": updated,
        "sedno": gen.sedno,
        "sededa": gen.sededa,
    })
}

pub struct Options<'a> {
    pub law_type: Option<&'a str>,
    pub law_ids: Vec<String>,
    pub limit: Option<usize>,
    pub jobs: usize,
    pub full: bool,
}

pub type Stats = BTreeMap<&'static str, u64>;

fn catalog_entry_changed(
    existing_doc: &Value,
    entry: &CatalogEntry,
    parsed: &ParsedPromulgation,
) -> bool {
    let revs = existing_doc["revisions"].as_array();
    let Some(revs) = revs else {
        return true;
    };
    let current = revs
        .iter()
        .find(|r| r["current_revision_status"].as_str() == Some("CurrentEnforced"));
    let Some(cur) = current else {
        return true;
    };
    let live_last = parse_japanese_date(&entry.last_amended_date_text);
    let cached_last = cur["amendment_promulgate_date"].as_str().map(str::to_string);
    let live_title = clean_title(&entry.title);
    let cached_title = cur["law_title"].as_str().unwrap_or("");
    let cached_num = existing_doc["law_info"]["law_num"].as_str().unwrap_or("");
    let has_unforced = !entry.unforced_flag.trim().is_empty();
    let has_cached_future = revs.iter().any(|r| {
        matches!(
            r["current_revision_status"].as_str(),
            Some("UnEnforced" | "Repeal")
        )
    });

    if live_title != cached_title || parsed.canonical_law_number != cached_num {
        return true;
    }
    if live_last.is_some() && live_last != cached_last {
        return true;
    }
    if has_unforced || has_cached_future {
        return true;
    }
    false
}

/// Incremental (or `--full`) fetch from D1-Law into `cache`.
pub fn fetch(
    jurisdiction: &Jurisdiction,
    client: &D1LawClient,
    cache: &Cache,
    o: &Options,
    log: &(dyn Fn(&str) + Sync),
) -> anyhow::Result<Stats> {
    let mut stats: Stats = BTreeMap::new();
    let catalog: Catalog = client.fetch_catalog()?;
    cache.write(&cache.laws_path(), &serde_json::to_value(&catalog)?)?;
    stats.insert("catalog_entries", catalog.entries.len() as u64);

    let id_map = assign_catalog_law_ids(&catalog.entries, jurisdiction);
    let updated = now_jst();
    let wanted_ids: HashSet<&str> = o.law_ids.iter().map(String::as_str).collect();
    let mut live_law_ids: HashSet<String> = HashSet::new();

    let mut targets: Vec<(&CatalogEntry, String, ParsedPromulgation)> = Vec::new();
    for entry in &catalog.entries {
        let Some((law_id, parsed)) = id_map.get(&entry.houcd) else {
            continue;
        };
        live_law_ids.insert(law_id.clone());
        if let Some(lt) = o.law_type.filter(|t| !t.is_empty()) {
            if parsed.law_type != lt {
                continue;
            }
        }
        if !wanted_ids.is_empty() && !wanted_ids.contains(law_id.as_str()) {
            continue;
        }
        let rev_path = cache.revisions_path(law_id);
        let needs_fetch = if o.full || !rev_path.exists() {
            true
        } else {
            match cache.read(&rev_path) {
                Ok(doc) => {
                    let missing_data = doc["revisions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|r| {
                            r["repeal_status"].as_str() != Some("Repeal")
                                && r["current_revision_status"].as_str() != Some("Repeal")
                                && !cache
                                    .data_path(r["law_revision_id"].as_str().unwrap_or_default())
                                    .exists()
                        });
                    let missing_srjbf21 = doc.get("srjbf21").is_none();
                    missing_data || missing_srjbf21 || catalog_entry_changed(&doc, entry, parsed)
                }
                Err(_) => true,
            }
        };
        if needs_fetch {
            targets.push((entry, law_id.clone(), parsed.clone()));
        }
    }

    if let Some(lim) = o.limit.filter(|&l| l > 0) {
        targets.truncate(lim);
    }
    stats.insert("targets", targets.len() as u64);
    let mut fetched_laws = 0u64;
    let mut fetched_upcoming = 0u64;
    let mut changed_laws = 0u64;
    let mut failures = 0u64;

    for (idx, (entry, law_id, parsed)) in targets.iter().enumerate() {
        let rev_path = cache.revisions_path(law_id);
        let existing_doc = if rev_path.exists() {
            cache.read(&rev_path).ok()
        } else {
            None
        };

        let bundle = match client.fetch_law_bundle(&entry.houcd, None, None) {
            Ok(b) => b,
            Err(e) => {
                failures += 1;
                let _ = cache.record_failure("law_bundle", law_id, &format!("{e:#}"));
                log(&format!("error fetching {law_id}: {e:#}"));
                continue;
            }
        };
        let srjbf21 =
            match client.fetch_amendment_history(&entry.houcd, &bundle.sedno, &bundle.sededa) {
                Ok(rows) => rows,
                Err(e) => {
                    log(&format!("warning SrJbF21 {law_id}: {e:#}"));
                    existing_doc
                        .as_ref()
                        .and_then(|d| serde_json::from_value(d["srjbf21"].clone()).ok())
                        .unwrap_or_default()
                }
            };

        let (cur_rev, _) = build_current_revision(
            jurisdiction,
            law_id,
            parsed,
            &entry.title,
            &entry.last_amended_date_text,
            &bundle,
            &srjbf21,
            &updated,
        );
        let cur_rid = cur_rev["law_revision_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();

        let mut revisions: Vec<Value> = Vec::new();
        let mut seen_rids: HashSet<String> = HashSet::new();
        if let Some(prev_doc) = &existing_doc {
            if let Some(prev_revs) = prev_doc["revisions"].as_array() {
                for pr in prev_revs {
                    let st = pr["current_revision_status"].as_str().unwrap_or("");
                    if st == "UnEnforced" || st == "Repeal" {
                        continue;
                    }
                    let prid = pr["law_revision_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    if prid.is_empty() || prid == cur_rid {
                        continue;
                    }
                    let mut historic = pr.clone();
                    historic["current_revision_status"] = json!("PreviousEnforced");
                    seen_rids.insert(prid);
                    revisions.push(historic);
                }
            }
        }
        seen_rids.insert(cur_rid.clone());
        revisions.push(cur_rev);

        let mut future_bundles: Vec<(String, LawBundle)> = Vec::new();
        let mut future_key_counts: HashMap<(String, String), usize> = HashMap::new();
        for gen in &bundle.enforcement_generations {
            if gen.is_current {
                continue;
            }
            let am_id = clean_room_law_id_for_num(
                &gen.amending_law_num,
                law_id,
                &jurisdiction.title_prefixes,
                &jurisdiction.name_ja,
            );
            let date_key = gen
                .enforced_date
                .clone()
                .unwrap_or_else(|| "undetermined".to_string());
            let cnt = future_key_counts
                .entry((date_key, am_id))
                .and_modify(|c| *c += 1)
                .or_insert(1);
            let disamb = (*cnt > 1).then_some(*cnt);
            let fut_rev = build_future_revision(
                jurisdiction,
                law_id,
                parsed,
                &entry.title,
                gen,
                &srjbf21,
                &updated,
                disamb,
            );
            let fut_rid = fut_rev["law_revision_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if !gen.is_repeal {
                match client.fetch_law_bundle(&entry.houcd, Some(&gen.sedno), Some(&gen.sededa)) {
                    Ok(fb) => {
                        future_bundles.push((fut_rid.clone(), fb));
                        fetched_upcoming += 1;
                    }
                    Err(e) => {
                        failures += 1;
                        let _ = cache.record_failure("law_data", &fut_rid, &format!("{e:#}"));
                        log(&format!("error fetching upcoming {fut_rid}: {e:#}"));
                        continue;
                    }
                }
            }
            if seen_rids.insert(fut_rid) {
                revisions.push(fut_rev);
            }
        }

        let doc = json!({
            "law_info": {
                "law_id": law_id,
                "law_num": parsed.canonical_law_number,
                "law_type": parsed.law_type,
                "title": clean_title(&entry.title),
                "enacted_date": parsed.enacted_date,
                "houcd": entry.houcd,
            },
            "srjbf21": srjbf21,
            "revisions": revisions,
        });
        let mut all_bundles: Vec<(&str, &LawBundle)> = Vec::with_capacity(1 + future_bundles.len());
        all_bundles.push((cur_rid.as_str(), &bundle));
        for (frid, fb) in &future_bundles {
            all_bundles.push((frid.as_str(), fb));
        }
        if persist_law_if_changed(cache, law_id, existing_doc.as_ref(), &doc, &all_bundles)? {
            changed_laws += 1;
        }
        fetched_laws += 1;
        if (idx + 1) % 50 == 0 || idx + 1 == targets.len() {
            log(&format!("fetched {}/{} laws", idx + 1, targets.len()));
        }
    }

    // Detect repealed laws (present in cache on full catalog scan, absent from live catalog)
    let mut repealed_detected = 0u64;
    if o.law_type.is_none() && o.law_ids.is_empty() && o.limit.is_none() {
        let eff_date = catalog.effective_as_of.clone().unwrap_or_else(today_jst);
        for rev_file in cache.revision_files()? {
            let Ok(mut doc) = cache.read(&rev_file) else {
                continue;
            };
            let lid = doc["law_info"]["law_id"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            if lid.is_empty() || live_law_ids.contains(&lid) {
                continue;
            }
            let already_repealed = doc["revisions"].as_array().is_some_and(|rs| {
                rs.iter().any(|r| {
                    r["current_revision_status"].as_str() == Some("Repeal")
                        && r["amendment_enforcement_date"]
                            .as_str()
                            .is_some_and(|d| d <= eff_date.as_str())
                })
            });
            if !already_repealed {
                let title = doc["law_info"]["title"]
                    .as_str()
                    .unwrap_or(&lid)
                    .to_string();
                let ltype = doc["law_info"]["law_type"]
                    .as_str()
                    .unwrap_or("Notice")
                    .to_string();
                let law_num_val = doc["law_info"]["law_num"].clone();
                let rid = make_revision_id(&lid, Some(&eff_date), Some(&lid), None);
                if let Some(arr) = doc["revisions"].as_array_mut() {
                    for r in arr.iter_mut() {
                        if r["current_revision_status"].as_str() == Some("CurrentEnforced") {
                            r["current_revision_status"] = json!("PreviousEnforced");
                        }
                    }
                    arr.push(json!({
                        "law_revision_id": rid,
                        "law_title": title,
                        "law_title_kana": Value::Null,
                        "abbrev": Value::Null,
                        "law_type": ltype,
                        "category": Value::Null,
                        "amendment_law_id": lid,
                        "amendment_law_num": law_num_val,
                        "amendment_law_title": Value::Null,
                        "amendment_promulgate_date": eff_date,
                        "amendment_enforcement_date": eff_date,
                        "amendment_enforcement_comment": Value::Null,
                        "repeal_status": "Repeal",
                        "current_revision_status": "Repeal",
                        "updated": updated,
                    }));
                }
                cache.write(&rev_file, &doc)?;
                repealed_detected += 1;
            }
        }
    }

    stats.insert("fetched_laws", fetched_laws);
    stats.insert("fetched_upcoming", fetched_upcoming);
    stats.insert("changed_laws", changed_laws);
    stats.insert("repealed_detected", repealed_detected);
    stats.insert("failures", failures);
    Ok(stats)
}

fn strip_updated(doc: &Value) -> Value {
    let mut cloned = doc.clone();
    if let Some(revs) = cloned.get_mut("revisions").and_then(Value::as_array_mut) {
        for r in revs {
            if let Some(obj) = r.as_object_mut() {
                obj.remove("updated");
            }
        }
    }
    cloned
}

/// Persist fetched bundles and the assembled `revisions` document into `cache` only when
/// semantic content (excluding `"updated"` timestamps) actually differs from existing cache files.
/// Returns `Ok(true)` if any file was written, `Ok(false)` when content is unchanged.
pub fn persist_law_if_changed(
    cache: &Cache,
    law_id: &str,
    existing_doc: Option<&Value>,
    new_doc: &Value,
    bundles: &[(&str, &LawBundle)],
) -> anyhow::Result<bool> {
    let mut data_changed = false;
    let mut to_write: Vec<(&str, Value)> = Vec::with_capacity(bundles.len());
    for &(rid, bundle) in bundles {
        let val = serde_json::to_value(bundle)?;
        let path = cache.data_path(rid);
        let same = path.exists() && cache.read(&path).ok().as_ref() == Some(&val);
        if !same {
            data_changed = true;
            to_write.push((rid, val));
        }
    }

    let doc_changed = match existing_doc {
        Some(prev) => strip_updated(prev) != strip_updated(new_doc),
        None => true,
    };

    if !data_changed && !doc_changed {
        return Ok(false);
    }

    for (rid, val) in to_write {
        cache.write(&cache.data_path(rid), &val)?;
    }
    cache.write(&cache.revisions_path(law_id), new_doc)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jurisdiction::Registry;

    #[test]
    fn unchanged_refetch_of_upcoming_law_preserves_updated_and_reports_zero_changes() {
        let reg = Registry::load_default().unwrap();
        let nagano = reg.get("nagano").unwrap();
        let parsed = parse_promulgation(
            "平成12年3月28日条例第6号",
            &nagano.title_prefixes,
            &nagano.name_ja,
        );
        let fut_gen = EnforcementGen {
            sedno: "2".into(),
            sededa: "1".into(),
            is_current: false,
            is_repeal: false,
            enforced_date: Some("2027-04-01".into()),
            enforcement_comment: None,
            enforced_label: "令和9年4月1日施行".into(),
            amending_law_num: "令和8年10月1日条例第50号".into(),
            amending_promulgated_date: Some("2026-10-01".into()),
        };
        let cur_bundle = LawBundle {
            enacted_header: "平成12年3月28日条例第6号".into(),
            last_amended_header: "令和7年3月25日条例第8号".into(),
            sedno: "1".into(),
            sededa: "1".into(),
            is_paginated: false,
            enforcement_generations: vec![fut_gen.clone()],
            mainjou_html: r#"<div id="mainjou">現行本文</div>"#.into(),
        };
        let fut_bundle = LawBundle {
            enacted_header: "平成12年3月28日条例第6号".into(),
            last_amended_header: "令和8年10月1日条例第50号".into(),
            sedno: "2".into(),
            sededa: "1".into(),
            is_paginated: false,
            enforcement_generations: vec![],
            mainjou_html: r#"<div id="mainjou">未施行本文</div>"#.into(),
        };

        let make_doc = |updated: &str, cur_b: &LawBundle| {
            let (cur_rev, _) = build_current_revision(
                nagano,
                "412-ord-006",
                &parsed,
                "情報公開条例",
                "令和7年3月25日",
                cur_b,
                &[],
                updated,
            );
            let fut_rev = build_future_revision(
                nagano,
                "412-ord-006",
                &parsed,
                "情報公開条例",
                &fut_gen,
                &[],
                updated,
                None,
            );
            let cur_rid = cur_rev["law_revision_id"].as_str().unwrap().to_string();
            let fut_rid = fut_rev["law_revision_id"].as_str().unwrap().to_string();
            let doc = json!({
                "law_info": {
                    "law_id": "412-ord-006",
                    "law_num": parsed.canonical_law_number,
                    "law_type": parsed.law_type,
                    "title": "情報公開条例",
                    "enacted_date": parsed.enacted_date,
                    "houcd": "H412901010006",
                },
                "srjbf21": [],
                "revisions": [cur_rev, fut_rev],
            });
            (cur_rid, fut_rid, doc)
        };

        let d = tempfile::tempdir().unwrap();
        let cache = Cache::new(d.path().join("cache"));

        // Day 1: initial write -> changed == true
        let (cur_rid, fut_rid, doc_day1) = make_doc("2026-12-20T04:00:00+09:00", &cur_bundle);
        let changed1 = persist_law_if_changed(
            &cache,
            "412-ord-006",
            None,
            &doc_day1,
            &[(&cur_rid, &cur_bundle), (&fut_rid, &fut_bundle)],
        )
        .unwrap();
        assert!(changed1);

        // Day 2: refetched with later `updated` timestamp but identical bundles/metadata -> changed == false
        let existing = cache.read(&cache.revisions_path("412-ord-006")).unwrap();
        let (_, _, doc_day2) = make_doc("2026-12-21T04:00:00+09:00", &cur_bundle);
        let changed2 = persist_law_if_changed(
            &cache,
            "412-ord-006",
            Some(&existing),
            &doc_day2,
            &[(&cur_rid, &cur_bundle), (&fut_rid, &fut_bundle)],
        )
        .unwrap();
        assert!(!changed2, "unchanged upcoming law must not count as changed");
        let after_day2 = cache.read(&cache.revisions_path("412-ord-006")).unwrap();
        assert_eq!(
            after_day2["revisions"][0]["updated"].as_str(),
            Some("2026-12-20T04:00:00+09:00"),
            "existing updated timestamp must be preserved"
        );
        assert_eq!(
            after_day2["revisions"][1]["updated"].as_str(),
            Some("2026-12-20T04:00:00+09:00")
        );

        // Day 3: future HTML actually changes -> changed == true and cache updated
        let mut fut_bundle_changed = fut_bundle.clone();
        fut_bundle_changed.mainjou_html = r#"<div id="mainjou">未施行本文・改訂</div>"#.into();
        let (_, _, doc_day3) = make_doc("2026-12-22T04:00:00+09:00", &cur_bundle);
        let changed3 = persist_law_if_changed(
            &cache,
            "412-ord-006",
            Some(&after_day2),
            &doc_day3,
            &[(&cur_rid, &cur_bundle), (&fut_rid, &fut_bundle_changed)],
        )
        .unwrap();
        assert!(changed3, "modified bundle HTML must count as changed");
        let after_day3 = cache.read(&cache.revisions_path("412-ord-006")).unwrap();
        assert_eq!(
            after_day3["revisions"][0]["updated"].as_str(),
            Some("2026-12-22T04:00:00+09:00")
        );
    }
}
