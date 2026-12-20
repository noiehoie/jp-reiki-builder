//! Gzip-compressed disk cache mirroring `Kohei-Wada/houritsu-builder/src/cache.rs`.

use std::collections::HashSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::Context;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde_json::{json, Value};

#[derive(Clone)]
pub struct Cache {
    pub root: PathBuf,
}

impl Cache {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Cache { root: root.into() }
    }

    pub fn laws_path(&self) -> PathBuf {
        self.root.join("laws.json.gz")
    }

    pub fn revisions_path(&self, law_id: &str) -> PathBuf {
        self.root
            .join("revisions")
            .join(format!("{law_id}.json.gz"))
    }

    pub fn data_path(&self, revision_id: &str) -> PathBuf {
        let law_id = revision_id.split('_').next().unwrap_or(revision_id);
        self.root
            .join("data")
            .join(law_id)
            .join(format!("{revision_id}.json.gz"))
    }

    pub fn write(&self, path: &Path, value: &Value) -> anyhow::Result<()> {
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_file_name(format!(
            "{}.tmp",
            path.file_name().unwrap().to_string_lossy()
        ));
        let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&serde_json::to_vec(value)?)?;
        fs::write(&tmp, gz.finish()?)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn read(&self, path: &Path) -> anyhow::Result<Value> {
        serde_json::from_slice(&self.read_raw(path)?).with_context(|| path.display().to_string())
    }

    pub fn read_raw(&self, path: &Path) -> anyhow::Result<Vec<u8>> {
        let gz = fs::read(path).with_context(|| path.display().to_string())?;
        let size = gz.len().checked_sub(4).map_or(0, |i| {
            u32::from_le_bytes(gz[i..].try_into().unwrap()) as usize
        });
        let mut raw = Vec::with_capacity(size.min(gz.len().saturating_mul(64)));
        GzDecoder::new(gz.as_slice())
            .read_to_end(&mut raw)
            .with_context(|| path.display().to_string())?;
        Ok(raw)
    }

    pub fn record_failure(&self, kind: &str, key: &str, error: &str) -> anyhow::Result<()> {
        fs::create_dir_all(&self.root)?;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("failures.jsonl"))?;
        writeln!(f, "{}", json!({"kind": kind, "key": key, "error": error}))?;
        Ok(())
    }

    pub fn revision_files(&self) -> anyhow::Result<Vec<PathBuf>> {
        let dir = self.root.join("revisions");
        if !dir.exists() {
            return Ok(vec![]);
        }
        let mut files: Vec<PathBuf> = fs::read_dir(dir)?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<_, _>>()?;
        files.retain(|p| p.to_string_lossy().ends_with(".json.gz"));
        files.sort();
        Ok(files)
    }

    pub fn not_found(&self) -> anyhow::Result<HashSet<String>> {
        let path = self.root.join("failures.jsonl");
        if !path.exists() {
            return Ok(HashSet::new());
        }
        let mut found = HashSet::new();
        for line in fs::read_to_string(path)?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let Ok(f) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let error = match &f["error"] {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if f["kind"] == "law_data" && error.starts_with("404") {
                found.insert(f["key"].as_str().unwrap_or_default().to_string());
            }
        }
        Ok(found)
    }
}
