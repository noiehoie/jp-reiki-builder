use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use sha1::{Digest, Sha1};

pub const COMMITTER: &str = "jp-reiki-builder <jp-reiki-builder@users.noreply.github.com>";

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Midnight JST of a `YYYY-MM-DD` date as a Unix time. git has no dates before the epoch, so
/// earlier days become 1970-01-02, the first midnight JST after it.
pub fn jst_midnight(date: &str) -> anyhow::Result<i64> {
    let parts: Vec<i64> = date
        .split('-')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|_| anyhow::anyhow!("bad date {date:?}"))?;
    let [y, m, d] = parts[..] else {
        anyhow::bail!("bad date {date:?}")
    };
    Ok((days_from_civil(y, m, d) * 86400 - 9 * 3600).max(86400 - 9 * 3600))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

static TMP: AtomicU64 = AtomicU64::new(0);

/// Stores data as a loose git blob, so compression runs in parallel workers instead of in fast-import.
pub fn write_blob(objects: &Path, data: &[u8]) -> anyhow::Result<String> {
    let mut raw = format!("blob {}\0", data.len()).into_bytes();
    raw.extend_from_slice(data);
    let sha = hex(&Sha1::digest(&raw));
    let path = objects.join(&sha[..2]).join(&sha[2..]);
    if !path.exists() {
        fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_file_name(format!(
            "{}.{}.{}.tmp",
            &sha[2..],
            std::process::id(),
            TMP.fetch_add(1, Ordering::Relaxed)
        ));
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(1));
        z.write_all(&raw)?;
        fs::write(&tmp, z.finish()?)?;
        fs::rename(&tmp, &path)?;
    }
    Ok(sha)
}

fn sanitize_author(raw: &str) -> String {
    raw.replace(['\r', '\n', '<', '>'], " ").trim().to_string()
}

pub struct Stream<W: Write> {
    out: W,
    mark: u64,
    marks: HashMap<String, u64>,
}

#[derive(Default)]
pub struct Commit<'a> {
    pub ref_: &'a str,
    pub date: &'a str,
    pub message: &'a str,
    pub files: BTreeMap<String, String>,
    pub blobs: BTreeMap<String, String>,
    pub deleted: BTreeSet<String>,
    pub from_ref: Option<&'a str>,
    pub author: Option<&'a str>,
}

impl<W: Write> Stream<W> {
    pub fn new(out: W) -> Self {
        Stream {
            out,
            mark: 0,
            marks: HashMap::new(),
        }
    }

    fn data(&mut self, text: &str) -> std::io::Result<()> {
        write!(self.out, "data {}\n{text}\n", text.len())
    }

    pub fn commit(&mut self, c: Commit) -> anyhow::Result<u64> {
        self.mark += 1;
        let ts = jst_midnight(c.date)?;
        let author = match c.author.map(sanitize_author).filter(|a| !a.is_empty()) {
            Some(a) => format!("{a} <>"),
            None => COMMITTER.to_string(),
        };
        write!(
            self.out,
            "commit {}\nmark :{}\nauthor {author} {ts} +0900\ncommitter {COMMITTER} {ts} +0900\n",
            c.ref_, self.mark
        )?;
        self.data(c.message)?;
        if let Some(from) = c.from_ref {
            match self.marks.get(from) {
                Some(m) => writeln!(self.out, "from :{m}")?,
                None => writeln!(self.out, "from {from}")?,
            }
        }
        for path in &c.deleted {
            writeln!(self.out, "D {path}")?;
        }
        let paths: BTreeSet<&String> = c.files.keys().chain(c.blobs.keys()).collect();
        for path in paths {
            match c.blobs.get(path) {
                Some(sha) => writeln!(self.out, "M 100644 {sha} {path}")?,
                None => {
                    writeln!(self.out, "M 100644 inline {path}")?;
                    self.data(&c.files[path])?;
                }
            }
        }
        writeln!(self.out)?;
        self.marks.insert(c.ref_.to_string(), self.mark);
        Ok(self.mark)
    }

    pub fn done(&mut self) -> std::io::Result<()> {
        self.out.write_all(b"done\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jst_midnight_values() {
        assert_eq!(jst_midnight("2017-03-01").unwrap(), 1488294000);
        assert_eq!(jst_midnight("1960-01-01").unwrap(), 54000);
    }
}
