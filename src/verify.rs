//! Live verification against a jurisdiction's D1-Law server,
//! mirroring `Kohei-Wada/houritsu-builder/src/verify.rs`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, Context};
use serde_json::json;

use crate::blob;
use crate::cleanroom::CleanroomChecker;
use crate::d1law::D1LawClient;
use crate::fetch::{
    assign_catalog_law_ids, build_current_revision, build_future_revision, jst, now_jst,
};
use crate::jurisdiction::Jurisdiction;
use crate::law::clean_room_law_id_for_num;

const DIFF_LINES: usize = 40;

pub struct Local {
    pub path: String,
    pub content: Vec<u8>,
    pub edited: bool,
    pub received: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Match,
    Mismatch { reason: String, diff: String },
}

fn git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn git_str(dir: &Path, args: &[&str]) -> Option<String> {
    git(dir, args).and_then(|b| String::from_utf8(b).ok())
}

fn field(content: &[u8], key: &str) -> Option<String> {
    let text = std::str::from_utf8(content).ok()?;
    let head = text.strip_prefix("---\n")?.split("\n---\n").next()?;
    let raw = head
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}: ")))?;
    serde_json::from_str(raw).ok()
}

fn find_law(repo: &Path, law_id: &str) -> anyhow::Result<PathBuf> {
    let shard: String = law_id.chars().take(3).collect();
    let laws = repo.join("laws");
    for entry in fs::read_dir(&laws).with_context(|| format!("{} has no laws", repo.display()))? {
        let path = entry?.path().join(&shard).join(format!("{law_id}.md"));
        if path.is_file() {
            return Ok(path);
        }
    }
    bail!("no file for {law_id} under {}", laws.display())
}

fn received(top: &Path) -> Option<String> {
    let head = git_str(top, &["rev-parse", "HEAD"])?;
    let log = git_str(
        top,
        &["log", "-g", "--date=unix", "--format=%H %gd", "HEAD"],
    )?;
    let time = log
        .lines()
        .map_while(|l| l.strip_prefix(head.trim())?.trim().strip_prefix("HEAD@{"))
        .last()?;
    Some(jst(time.trim_end_matches('}').parse().ok()?))
}

/// Locate `target` (a file path OR bare `law_id` in `repo`), optionally at `--revision`.
pub fn locate(repo: &Path, target: &str, revision: Option<&str>) -> anyhow::Result<Local> {
    let file = if Path::new(target).is_file() {
        PathBuf::from(target)
    } else if repo.join(target).is_file() {
        repo.join(target)
    } else {
        find_law(repo, target)?
    };
    let dir = fs::canonicalize(&file)?
        .parent()
        .context("a file has a parent")?
        .to_path_buf();
    let top = PathBuf::from(
        git_str(&dir, &["rev-parse", "--show-toplevel"])
            .with_context(|| format!("{} is not in a git checkout", file.display()))?
            .trim(),
    );
    let rel = fs::canonicalize(&file)?
        .strip_prefix(&top)?
        .to_string_lossy()
        .into_owned();
    let received = received(&top);
    let Some(rid) = revision else {
        let status = git_str(&top, &["status", "--porcelain", "--", &rel]).unwrap_or_default();
        return Ok(Local {
            path: rel,
            content: fs::read(&file)?,
            edited: !status.is_empty(),
            received,
        });
    };
    let needle = format!("revision_id: {}", serde_json::to_string(rid)?);
    let commits = git_str(
        &top,
        &["log", "--format=%H", "-S", &needle, "HEAD", "--", &rel],
    )
    .unwrap_or_default();
    for c in commits.lines() {
        if let Some(content) = git(&top, &["show", &format!("{c}:{rel}")]) {
            if field(&content, "revision_id").as_deref() == Some(rid) {
                return Ok(Local {
                    path: format!("{rel} at {}", &c[..12]),
                    content,
                    edited: false,
                    received,
                });
            }
        }
    }
    bail!("{rel} has no revision {rid} in the history of HEAD")
}

fn diff(local: &[u8], remote: &[u8]) -> anyhow::Result<String> {
    let d = tempfile::tempdir()?;
    fs::write(d.path().join("local.md"), local)?;
    fs::write(d.path().join("d1-law.md"), remote)?;
    let out = Command::new("git")
        .args(["diff", "--no-index", "--no-color", "--no-prefix", "-U1"])
        .args(["local.md", "d1-law.md"])
        .current_dir(d.path())
        .output()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = text.lines().collect();
    let mut shown = lines[..lines.len().min(DIFF_LINES)].join("\n");
    if lines.len() > DIFF_LINES {
        shown += &format!("\n... {} more lines", lines.len() - DIFF_LINES);
    }
    Ok(shown)
}

fn reason(local: &Local, live_rid: &str, local_rid: &str) -> String {
    if local.edited {
        return "local content differs: the file is not as committed in this checkout".to_string();
    }
    if live_rid != local_rid {
        return format!(
            "D1-Law updated since the build: server now serves revision {live_rid} instead of {local_rid}"
        );
    }
    match &local.received {
        Some(t) => format!(
            "the commit differs from D1-Law (checkout received HEAD at {t}); \
             either the commit was changed or D1-Law updated the text in place"
        ),
        None => "the commit differs from D1-Law, and the checkout has no reflog time".to_string(),
    }
}

/// Refetch the law named in `local`'s frontmatter from live D1-Law, render it with the
/// build's code, and compare bytes.
pub fn check(
    jurisdiction: &Jurisdiction,
    cleanroom: &CleanroomChecker,
    client: &D1LawClient,
    local: &Local,
    requested_revision: Option<&str>,
) -> anyhow::Result<Verdict> {
    let (law_id, rid) = match (
        field(&local.content, "law_id"),
        field(&local.content, "revision_id"),
    ) {
        (Some(l), Some(r)) => (l, r),
        _ => bail!("{} has no law_id and revision_id frontmatter", local.path),
    };

    let catalog = client.fetch_catalog()?;
    let id_map = assign_catalog_law_ids(&catalog.entries, jurisdiction);
    let Some((entry, parsed)) = catalog.entries.iter().find_map(|e| {
        let (lid, parsed) = id_map.get(&e.houcd)?;
        (lid == &law_id).then_some((e, parsed))
    }) else {
        return Ok(Verdict::Mismatch {
            reason: format!("D1-Law updated since the build: it no longer lists law {law_id}"),
            diff: String::new(),
        });
    };

    let cur_bundle = client.fetch_law_bundle(&entry.houcd, None, None)?;
    let srjbf21 = client
        .fetch_amendment_history(&entry.houcd, &cur_bundle.sedno, &cur_bundle.sededa)
        .unwrap_or_default();
    let updated = now_jst();
    let law_info = json!({
        "law_id": law_id,
        "law_num": parsed.canonical_law_number,
        "law_type": parsed.law_type,
        "title": entry.title,
        "enacted_date": parsed.enacted_date,
    });

    let (cur_rev, _) = build_current_revision(
        jurisdiction,
        &law_id,
        parsed,
        &entry.title,
        &entry.last_amended_date_text,
        &cur_bundle,
        &srjbf21,
        &updated,
    );
    let cur_rid = cur_rev["law_revision_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();

    // Check if local revision matches a live future (upcoming) generation
    let mut future_key_counts: HashMap<(String, String), usize> = HashMap::new();
    for gen in &cur_bundle.enforcement_generations {
        if gen.is_current {
            continue;
        }
        let am_id = clean_room_law_id_for_num(
            &gen.amending_law_num,
            &law_id,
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
            &law_id,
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
        if fut_rid == rid {
            if gen.is_repeal {
                bail!("revision {rid} is a scheduled repeal (no body to verify)");
            }
            let fut_bundle =
                client.fetch_law_bundle(&entry.houcd, Some(&gen.sedno), Some(&gen.sededa))?;
            let (live_md, _) = blob::text(
                jurisdiction,
                cleanroom,
                &law_info,
                &fut_rev,
                &fut_bundle.mainjou_html,
                &fut_rid,
            )?;
            if live_md.as_bytes() == local.content {
                return Ok(Verdict::Match);
            }
            return Ok(Verdict::Mismatch {
                reason: reason(local, &fut_rid, &rid),
                diff: diff(&local.content, live_md.as_bytes())?,
            });
        }
    }

    // If --revision explicitly asked for a superseded past revision not served by D1-Law, exit 2
    if let Some(req_rid) = requested_revision {
        if req_rid != cur_rid {
            bail!(
                "{} D1-Law does not serve superseded past revisions (server returns システムエラー); \
                 requested revision {req_rid} is not current ({cur_rid}) or an upcoming generation",
                jurisdiction.name_en
            );
        }
    }

    let (live_md, _) = blob::text(
        jurisdiction,
        cleanroom,
        &law_info,
        &cur_rev,
        &cur_bundle.mainjou_html,
        &cur_rid,
    )?;
    if live_md.as_bytes() == local.content {
        return Ok(Verdict::Match);
    }
    Ok(Verdict::Mismatch {
        reason: reason(local, &cur_rid, &rid),
        diff: diff(&local.content, live_md.as_bytes())?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_finds_by_path_and_by_bare_law_id_and_revision() {
        let d = tempfile::tempdir().unwrap();
        let repo = d.path();
        git(repo, &["init", "-q", "-b", "main"]).unwrap();
        let path = repo.join("laws/ordinance/412/412-ord-006.md");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let old = "---\nlaw_id: \"412-ord-006\"\nrevision_id: \"R1\"\n---\n\nold\n";
        let new = "---\nlaw_id: \"412-ord-006\"\nrevision_id: \"R2\"\n---\n\nnew\n";
        for content in [old, new] {
            fs::write(&path, content).unwrap();
            git(repo, &["add", "-A"]).unwrap();
            git(
                repo,
                &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "c"],
            )
            .unwrap();
        }
        let by_id = locate(repo, "412-ord-006", None).unwrap();
        assert_eq!(by_id.path, "laws/ordinance/412/412-ord-006.md");
        assert_eq!(by_id.content, new.as_bytes());
        assert!(!by_id.edited);

        let by_path = locate(Path::new("/nonexistent"), path.to_str().unwrap(), None).unwrap();
        assert_eq!(by_path.path, "laws/ordinance/412/412-ord-006.md");

        let at_r1 = locate(repo, "412-ord-006", Some("R1")).unwrap();
        assert_eq!(at_r1.content, old.as_bytes());
        assert!(at_r1.path.starts_with("laws/ordinance/412/412-ord-006.md at "));
        assert!(locate(repo, "412-ord-006", Some("R9")).is_err());
    }
}
