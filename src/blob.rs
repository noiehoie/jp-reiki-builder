//! Rendering one revision to a loose git blob with mandatory fidelity, clean-room, and rumdl gates.

use std::path::Path;

use anyhow::Context;
use rayon::prelude::*;
use serde_json::Value;

use crate::cache::Cache;
use crate::cleanroom::CleanroomChecker;
use crate::fastimport::write_blob;
use crate::fidelity;
use crate::frontmatter::frontmatter;
use crate::history::Revision;
use crate::jurisdiction::Jurisdiction;
use crate::lint::Linter;
use crate::render::{render_mainjou, Counts};

pub struct Rendered {
    pub sha: String,
    pub unknown: Counts,
    pub warnings: Vec<String>,
}

/// Render a revision's complete Markdown file (frontmatter + body) and run fidelity + cleanroom gates.
pub fn text(
    jurisdiction: &Jurisdiction,
    cleanroom: &CleanroomChecker,
    law_info: &Value,
    rev: &Value,
    mainjou_html: &str,
    revision_id: &str,
) -> anyhow::Result<(String, Counts)> {
    let title = rev["law_title"]
        .as_str()
        .or_else(|| law_info["title"].as_str())
        .unwrap_or_default();
    let rendered = render_mainjou(mainjou_html, title);
    fidelity::check(mainjou_html, &rendered.markdown, revision_id)?;
    let full = frontmatter(
        law_info,
        rev,
        rendered.extract,
        &jurisdiction.official_source_url,
    ) + &rendered.markdown;
    cleanroom.check_content(revision_id, &full)?;
    Ok((full, rendered.unknown))
}

fn render(
    jurisdiction: &Jurisdiction,
    cleanroom: &CleanroomChecker,
    cache: &Cache,
    objects: &Path,
    r: &Revision,
    linter: Option<&Linter>,
) -> anyhow::Result<Rendered> {
    #[derive(serde::Deserialize)]
    struct Data {
        mainjou_html: String,
    }
    let raw = cache.read_raw(&cache.data_path(r.revision_id()))?;
    let data: Data = serde_json::from_slice(&raw).with_context(|| r.revision_id().to_string())?;
    let (content, unknown) = text(
        jurisdiction,
        cleanroom,
        &r.law_info,
        &r.rev,
        &data.mainjou_html,
        r.revision_id(),
    )?;
    let warnings = match linter {
        Some(l) => l.check(
            &format!(
                "{}/{}.md",
                r.path().trim_end_matches(".md"),
                r.revision_id()
            ),
            &content,
        )?,
        None => vec![],
    };
    Ok(Rendered {
        sha: write_blob(objects, content.as_bytes())?,
        unknown,
        warnings,
    })
}

pub fn render_all(
    jurisdiction: &Jurisdiction,
    cleanroom: &CleanroomChecker,
    cache: &Cache,
    objects: &Path,
    todo: &[&Revision],
    linter: Option<&Linter>,
    jobs: usize,
) -> anyhow::Result<Vec<Rendered>> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(jobs.max(1))
        .build()?;
    pool.install(|| {
        todo.par_iter()
            .map(|r| render(jurisdiction, cleanroom, cache, objects, r, linter))
            .collect()
    })
}
