//! Offline, deterministic repository builder mirroring `Kohei-Wada/houritsu-builder/src/build.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::BufWriter;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context};
use rayon::prelude::*;
use serde_json::{json, Value};

use crate::blob::render_all;
use crate::cache::Cache;
use crate::cleanroom::CleanroomChecker;
use crate::fastimport::{Commit, Stream};
use crate::git;
use crate::history::{load_revisions, plan, Group, Revision};
use crate::jurisdiction::Jurisdiction;
use crate::lint::{self, Linter};
use crate::render::Counts;
use crate::reuse::{self, Entries, Entry};

pub const MARKER: &str = ".git/jp-reiki-build";
const GITATTRIBUTES: &str = "*.md diff=markdown\n";

pub struct Options {
    pub law_type: Option<String>,
    pub lint: bool,
    pub jobs: usize,
    pub lint_config: Option<String>,
    pub code_version: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            law_type: None,
            lint: true,
            jobs: std::thread::available_parallelism().map_or(1, |n| n.get()),
            lint_config: None,
            code_version: None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub struct Report {
    pub commits_main: usize,
    pub commits_upcoming: usize,
    pub files: usize,
    pub rendered: usize,
    pub excluded: Vec<String>,
    pub skipped: Vec<String>,
    pub unknown: Counts,
    pub lint: &'static str,
}

impl Report {
    pub fn to_json(&self, with_unknown: bool) -> Value {
        let mut unknown: Vec<(&String, &u64)> = self.unknown.iter().collect();
        unknown.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        let mut v = json!({
            "commits_main": self.commits_main,
            "commits_upcoming": self.commits_upcoming,
            "files": self.files,
            "rendered": self.rendered,
            "excluded": self.excluded,
            "skipped": self.skipped,
        });
        if with_unknown {
            v["unknown"] = Value::Object(
                unknown
                    .into_iter()
                    .map(|(k, n)| (k.clone(), json!(n)))
                    .collect(),
            );
        }
        v["lint"] = json!(self.lint);
        v
    }
}

fn clear(path: &Path) -> anyhow::Result<()> {
    if path.exists() && fs::read_dir(path)?.next().is_some() {
        if !path.join(MARKER).exists() {
            bail!(
                "{} is not empty and not a previous build; refusing to touch it",
                path.display()
            );
        }
        fs::remove_dir_all(path)?;
    }
    fs::create_dir_all(path)?;
    Ok(())
}

fn prepare(staging: &Path) -> anyhow::Result<()> {
    clear(staging)?;
    git::run(staging, &["init", "-q", "-b", "main", "."])?;
    fs::write(staging.join(MARKER), "created by jp-reiki-builder\n")?;
    Ok(())
}

struct Streamed {
    files: usize,
    entries: Entries,
    unknown: Counts,
}

#[allow(clippy::too_many_arguments)]
fn stream(
    jurisdiction: &Jurisdiction,
    cleanroom: &CleanroomChecker,
    cache: &Cache,
    staging: &Path,
    main: &[Group],
    upcoming: &[Group],
    linter: Option<&Linter>,
    jobs: usize,
    previous: &HashMap<String, Entry>,
) -> anyhow::Result<Streamed> {
    let readme_en = jurisdiction.render_readme_en();
    let readme_ja = jurisdiction.render_readme_ja();
    let license = jurisdiction.render_license();

    // Check clean-room on all root assets before emitting root commit
    for (name, content) in [
        ("README.md", readme_en.as_str()),
        ("README.ja.md", readme_ja.as_str()),
        ("LICENSE", license.as_str()),
        (".rumdl.toml", lint::CONFIG),
        (".gitattributes", GITATTRIBUTES),
    ] {
        cleanroom.check_content(name, content)?;
    }

    let all: Vec<&Revision> = main
        .iter()
        .chain(upcoming)
        .flat_map(|g| &g.revisions)
        .filter(|r| !r.repealed())
        .collect();
    let keys: HashMap<String, String> = all
        .par_iter()
        .map(|r| {
            Ok((
                r.revision_id().to_string(),
                reuse::input_key(cache, r, &jurisdiction.official_source_url)?,
            ))
        })
        .collect::<anyhow::Result<_>>()?;
    let hits: HashMap<&str, &Entry> = all
        .iter()
        .filter_map(|r| {
            previous
                .get(r.revision_id())
                .filter(|e| e.0 == keys[r.revision_id()])
                .map(|e| (r.revision_id(), e))
        })
        .collect();
    let todo: Vec<&Revision> = all
        .iter()
        .copied()
        .filter(|r| !hits.contains_key(r.revision_id()))
        .collect();
    let rendered = render_all(
        jurisdiction,
        cleanroom,
        cache,
        &staging.join(".git/objects"),
        &todo,
        linter,
        jobs,
    )?;
    let warnings: Vec<&str> = rendered
        .iter()
        .flat_map(|r| &r.warnings)
        .map(String::as_str)
        .collect();
    if !warnings.is_empty() {
        let log = warnings.join("\n") + "\n";
        fs::write(cache.root.join("lint.log"), &log)?;
        let head: String = log.chars().take(4000).collect();
        bail!("rumdl failed (full log: lint.log in cache):\n{head}");
    }
    let mut rendered = rendered.into_iter().map(|r| (r.sha, r.unknown));

    let mut proc = Command::new("git")
        .args(["fast-import", "--quiet", "--done"])
        .current_dir(staging)
        .stdin(Stdio::piped())
        .spawn()?;
    let result = (|| -> anyhow::Result<Streamed> {
        let mut s = Stream::new(BufWriter::new(proc.stdin.take().unwrap()));
        // Root commit: 1970-01-02T00:00:00+09:00 (or earliest enforced date), identical to houritsu
        let root_date = main
            .first()
            .map_or("1970-01-02".to_string(), Group::commit_date);
        s.commit(Commit {
            ref_: "refs/heads/main",
            date: &root_date,
            message: "リポジトリの初期化\n",
            files: BTreeMap::from([
                ("README.md".to_string(), readme_en),
                ("README.ja.md".to_string(), readme_ja),
                ("LICENSE".to_string(), license),
                (".rumdl.toml".to_string(), lint::CONFIG.to_string()),
                (".gitattributes".to_string(), GITATTRIBUTES.to_string()),
            ]),
            ..Default::default()
        })?;
        let mut out = Streamed {
            files: 0,
            entries: BTreeMap::new(),
            unknown: Counts::new(),
        };
        for (ref_, groups) in [("refs/heads/main", main), ("refs/heads/upcoming", upcoming)] {
            for (i, g) in groups.iter().enumerate() {
                let (mut blobs, mut deleted) = (BTreeMap::new(), BTreeSet::new());
                for r in &g.revisions {
                    if r.repealed() {
                        deleted.insert(r.path());
                        continue;
                    }
                    let (sha, found) = match hits.get(r.revision_id()) {
                        Some(e) => (e.1.clone(), e.2.clone()),
                        None => rendered.next().expect("one render per revision"),
                    };
                    for (k, n) in &found {
                        *out.unknown.entry(k.clone()).or_default() += n;
                    }
                    if blobs.insert(r.path(), sha.clone()).is_some() {
                        bail!("two revisions of {} in one commit", r.path());
                    }
                    out.entries.insert(
                        r.revision_id().to_string(),
                        (keys[r.revision_id()].clone(), sha, found),
                    );
                    out.files += 1;
                }
                let (date, message, author) = (g.commit_date(), g.message(), g.author());
                cleanroom.check_content(&format!("commit:{date}"), &message)?;
                s.commit(Commit {
                    ref_,
                    date: &date,
                    message: &message,
                    blobs,
                    deleted,
                    from_ref: (ref_.ends_with("upcoming") && i == 0).then_some("refs/heads/main"),
                    author: Some(&author),
                    ..Default::default()
                })?;
            }
        }
        s.done()?;
        Ok(out)
    })();
    if result.is_err() {
        let _ = proc.kill();
    }
    let status = proc.wait()?;
    let out = result?;
    if !status.success() {
        bail!("git fast-import failed");
    }
    Ok(out)
}

pub fn build(
    jurisdiction: &Jurisdiction,
    cleanroom: &CleanroomChecker,
    cache: &Cache,
    out: &Path,
    o: &Options,
) -> anyhow::Result<Report> {
    let name = out
        .file_name()
        .context("output path has no name")?
        .to_string_lossy();
    let staging = out.with_file_name(format!("{name}.building"));
    if out.exists() && fs::read_dir(out)?.next().is_some() && !out.join(MARKER).exists() {
        bail!(
            "{} is not empty and not a previous build; refusing to touch it",
            out.display()
        );
    }
    prepare(&staging)?;
    let version = o
        .code_version
        .clone()
        .unwrap_or_else(|| reuse::code_version().to_string());
    let linter = match (o.lint, &o.lint_config) {
        (false, _) => None,
        (true, config) => Some(Linter::new(config.as_deref().unwrap_or(lint::CONFIG))?),
    };
    let result = (|| -> anyhow::Result<Report> {
        let previous = if out.join(MARKER).exists() {
            reuse::load(cache, out, &version)?
        } else {
            HashMap::new()
        };
        let alternates = staging.join(".git/objects/info/alternates");
        if !previous.is_empty() {
            fs::write(
                &alternates,
                format!(
                    "{}\n",
                    fs::canonicalize(out.join(".git/objects"))?.display()
                ),
            )?;
        }
        let loaded = load_revisions(cache, o.law_type.as_deref())?;
        if !loaded.excluded.is_empty() {
            bail!(
                "{} laws miss revision text that a fetch may still get: {}",
                loaded.excluded.len(),
                loaded.excluded.join(" ")
            );
        }
        let (main, upcoming) = plan(loaded.revisions, &crate::fetch::today_jst());
        let streamed = stream(
            jurisdiction,
            cleanroom,
            cache,
            &staging,
            &main,
            &upcoming,
            linter.as_ref(),
            o.jobs,
            &previous,
        )?;
        git::run(&staging, &["reset", "-q", "--hard", "main"])?;
        if upcoming.is_empty() {
            git::run(&staging, &["branch", "-f", "upcoming", "main"])?;
        }
        git::run(&staging, &["repack", "-adq"])?;
        fs::remove_file(&alternates).or_else(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(e)
            }
        })?;
        let report = Report {
            commits_main: main.len(),
            commits_upcoming: upcoming.len(),
            files: streamed.files,
            rendered: streamed
                .entries
                .iter()
                .filter(|(rid, e)| previous.get(*rid) != Some(e))
                .count(),
            excluded: loaded.excluded,
            skipped: loaded.skipped,
            unknown: streamed.unknown,
            lint: if o.lint { "ok" } else { "skipped" },
        };
        git::copy_remote_config(out, &staging)?;
        clear(out)?;
        fs::remove_dir(out)?;
        fs::rename(&staging, out)?;
        if o.lint {
            reuse::save(cache, &version, &streamed.entries)?;
        }
        Ok(report)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    let report = result?;
    fs::create_dir_all(&cache.root)?;
    fs::write(
        cache.root.join("build-report.json"),
        serde_json::to_string_pretty(&report.to_json(true))?,
    )?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::d1law::LawBundle;
    use crate::fetch::build_current_revision;
    use crate::jurisdiction::Registry;
    use crate::law::parse_promulgation;

    #[test]
    fn builds_deterministic_main_and_upcoming_with_six_root_items() {
        let reg = Registry::load_default().unwrap();
        let nagano = reg.get("nagano").unwrap();
        let cleanroom = CleanroomChecker::from_registry(&reg);

        let d = tempfile::tempdir().unwrap();
        let cache = Cache::new(d.path().join("cache"));
        let parsed = parse_promulgation(
            "平成12年3月28日条例第6号",
            &nagano.title_prefixes,
            &nagano.name_ja,
        );
        let bundle = LawBundle {
            enacted_header: "平成12年3月28日条例第6号".into(),
            last_amended_header: "令和7年3月25日条例第8号".into(),
            sedno: "5".into(),
            sededa: "1".into(),
            is_paginated: false,
            enforcement_generations: vec![],
            mainjou_html: r#"<div id="mainjou"><div class="jo-main"><div id="h:hL20" class="contents-lineheight-2">第１条　テスト本文。</div><div id="h:kO10" class="contents-lineheight-2">附　則</div><div id="h:kL20" class="contents-lineheight-2">この条例は、令和７年６月１日から施行する。</div></div></div>"#.into(),
        };
        let (rev, _) = build_current_revision(
            nagano,
            "412-ord-006",
            &parsed,
            "情報公開条例",
            "令和7年3月25日",
            &bundle,
            &[],
            "2026-12-06T00:00:00+09:00",
        );
        let rid = rev["law_revision_id"].as_str().unwrap().to_string();
        cache
            .write(&cache.data_path(&rid), &serde_json::to_value(&bundle).unwrap())
            .unwrap();
        cache
            .write(
                &cache.revisions_path("412-ord-006"),
                &json!({
                    "law_info": {
                        "law_id": "412-ord-006",
                        "law_num": parsed.canonical_law_number,
                        "law_type": parsed.law_type,
                        "title": "情報公開条例",
                        "enacted_date": parsed.enacted_date,
                    },
                    "srjbf21": [],
                    "revisions": [rev],
                }),
            )
            .unwrap();

        let out_a = d.path().join("a");
        let out_b = d.path().join("b");
        let rep = build(
            nagano,
            &cleanroom,
            &cache,
            &out_a,
            &Options {
                lint: true,
                jobs: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.commits_main, 1);
        assert_eq!(rep.lint, "ok");
        build(
            nagano,
            &cleanroom,
            &cache,
            &out_b,
            &Options {
                lint: true,
                jobs: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            git::run(&out_a, &["rev-parse", "main"]).unwrap(),
            git::run(&out_b, &["rev-parse", "main"]).unwrap()
        );
        assert_eq!(
            git::run(&out_a, &["rev-parse", "upcoming"]).unwrap(),
            git::run(&out_b, &["rev-parse", "upcoming"]).unwrap()
        );
        for branch in ["main", "upcoming"] {
            let top = git::run(&out_a, &["ls-tree", "--name-only", branch]).unwrap();
            assert_eq!(
                top.lines().collect::<Vec<_>>(),
                [
                    ".gitattributes",
                    ".rumdl.toml",
                    "LICENSE",
                    "README.ja.md",
                    "README.md",
                    "laws"
                ]
            );
        }
        let md = git::run(&out_a, &["show", "main:laws/ordinance/412/412-ord-006.md"]).unwrap();
        assert!(md.contains(&format!("source: \"{}\"", nagano.official_source_url)));
        assert!(!md.contains("d1-law.com"));
        assert!(!md.contains(&nagano.jctcd));
    }
}
