//! The cache as one stream for storage off the build host. Per-file gzip hides the redundancy
//! between revisions of a law, so `pack` writes every `.json.gz` decompressed and `unpack`
//! recompresses it with the same encoder as `Cache::write`. Files the builder wrote come back
//! byte-identical; others (gzipped by the Python builder) come back as the builder would write
//! them, which only changes their render-reuse key once. Compress the stream outside, e.g. with
//! `zstd --long=31`: the revisions of a law are next to each other but megabytes apart.

use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use rayon::prelude::*;

const MAGIC: &[u8] = b"houritsu-cache-archive 1\n";
const END: u8 = 0;
const GZIP: u8 = 1;
const PLAIN: u8 = 2;
/// Files decompressed or recompressed at a time: bounds memory to a few hundred MB.
const BATCH: usize = 256;

#[derive(Debug, Default, serde::Serialize)]
pub struct Stats {
    pub files: usize,
    pub bytes: u64,
}

fn files(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = vec![];
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
            let e = e?;
            let path = e.path();
            if e.file_type()?.is_dir() {
                dirs.push(path);
            } else if !path.to_string_lossy().ends_with(".tmp") {
                out.push(path.strip_prefix(root)?.to_path_buf());
            }
        }
    }
    out.sort();
    Ok(out)
}

pub fn pack(cache: &Path, out: impl Write) -> anyhow::Result<Stats> {
    let mut out = BufWriter::with_capacity(1 << 20, out);
    out.write_all(MAGIC)?;
    let mut stats = Stats::default();
    for batch in files(cache)?.chunks(BATCH) {
        let entries = batch
            .par_iter()
            .map(|rel| {
                let path = cache.join(rel);
                let bytes = fs::read(&path).with_context(|| path.display().to_string())?;
                let name = rel.to_str().context("non-UTF-8 path")?;
                if name.ends_with(".json.gz") {
                    let mut raw = vec![];
                    GzDecoder::new(bytes.as_slice())
                        .read_to_end(&mut raw)
                        .with_context(|| path.display().to_string())?;
                    Ok((GZIP, name, raw))
                } else {
                    Ok((PLAIN, name, bytes))
                }
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        for (kind, name, data) in entries {
            out.write_all(&[kind])?;
            out.write_all(&u16::try_from(name.len())?.to_le_bytes())?;
            out.write_all(name.as_bytes())?;
            out.write_all(&(data.len() as u64).to_le_bytes())?;
            out.write_all(&data)?;
            stats.files += 1;
            stats.bytes += data.len() as u64;
        }
    }
    out.write_all(&[END])?;
    out.flush()?;
    Ok(stats)
}

fn write_entry(cache: &Path, kind: u8, name: &str, data: &[u8]) -> anyhow::Result<()> {
    let path = cache.join(name);
    fs::create_dir_all(path.parent().unwrap())?;
    if kind == GZIP {
        let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(data)?;
        fs::write(&path, gz.finish()?)?;
    } else {
        fs::write(&path, data)?;
    }
    Ok(())
}

/// Restores a packed cache into `cache`, which must be missing or empty.
pub fn unpack(input: impl Read, cache: &Path) -> anyhow::Result<Stats> {
    if cache.exists() {
        ensure!(
            fs::read_dir(cache)?.next().is_none(),
            "{} is not empty",
            cache.display()
        );
    }
    fs::create_dir_all(cache)?;
    let mut input = BufReader::with_capacity(1 << 20, input);
    let mut magic = vec![0; MAGIC.len()];
    input.read_exact(&mut magic).context("reading the header")?;
    ensure!(magic == MAGIC, "not a houritsu cache archive");
    let mut stats = Stats::default();
    let mut batch: Vec<(u8, String, Vec<u8>)> = vec![];
    loop {
        let mut kind = [0];
        input.read_exact(&mut kind).context("archive cut short")?;
        if kind[0] != END {
            ensure!(
                kind[0] == GZIP || kind[0] == PLAIN,
                "bad entry kind {}",
                kind[0]
            );
            let mut len = [0; 2];
            input.read_exact(&mut len)?;
            let mut name = vec![0; u16::from_le_bytes(len) as usize];
            input.read_exact(&mut name)?;
            let name = String::from_utf8(name)?;
            let rel = Path::new(&name);
            if rel.is_absolute() || rel.components().any(|c| c.as_os_str() == "..") {
                bail!("unsafe path in archive: {name}");
            }
            let mut len = [0; 8];
            input.read_exact(&mut len)?;
            let mut data = vec![];
            (&mut input)
                .take(u64::from_le_bytes(len))
                .read_to_end(&mut data)?;
            ensure!(
                data.len() as u64 == u64::from_le_bytes(len),
                "archive cut short"
            );
            stats.files += 1;
            stats.bytes += data.len() as u64;
            batch.push((kind[0], name, data));
        }
        if batch.len() == BATCH || (kind[0] == END && !batch.is_empty()) {
            batch
                .par_iter()
                .try_for_each(|(kind, name, data)| write_entry(cache, *kind, name, data))?;
            batch.clear();
        }
        if kind[0] == END {
            break;
        }
    }
    ensure!(
        input.fill_buf()?.is_empty(),
        "trailing data after the archive"
    );
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::Cache;
    use serde_json::json;

    #[test]
    fn roundtrip_is_byte_identical() {
        let src = tempfile::tempdir().unwrap();
        let c = Cache::new(src.path());
        c.write(&c.laws_path(), &json!({"laws": ["全角　空白"]}))
            .unwrap();
        c.write(&c.data_path("A_1_X"), &json!({"text": "x".repeat(100_000)}))
            .unwrap();
        fs::write(src.path().join("failures.jsonl"), "{}\n").unwrap();
        fs::write(src.path().join("rendered.json.tmp"), "partial").unwrap();
        let mut stream = vec![];
        let packed = pack(src.path(), &mut stream).unwrap();
        assert_eq!(packed.files, 3);

        let dst = tempfile::tempdir().unwrap();
        let out = dst.path().join("cache");
        let unpacked = unpack(stream.as_slice(), &out).unwrap();
        assert_eq!(unpacked.files, 3);
        for rel in ["laws.json.gz", "data/A/A_1_X.json.gz", "failures.jsonl"] {
            assert_eq!(
                fs::read(src.path().join(rel)).unwrap(),
                fs::read(out.join(rel)).unwrap(),
                "{rel}"
            );
        }
        assert!(!out.join("rendered.json.tmp").exists());
    }

    #[test]
    fn rejects_bad_input() {
        let dst = tempfile::tempdir().unwrap();
        assert!(unpack(&b"nope"[..], &dst.path().join("a")).is_err());
        let mut cut = MAGIC.to_vec();
        cut.push(PLAIN);
        assert!(unpack(cut.as_slice(), &dst.path().join("b")).is_err());
        let mut evil = MAGIC.to_vec();
        evil.push(PLAIN);
        evil.extend(5u16.to_le_bytes());
        evil.extend(b"../x1");
        evil.extend(0u64.to_le_bytes());
        evil.push(END);
        assert!(unpack(evil.as_slice(), &dst.path().join("c")).is_err());
        fs::create_dir(dst.path().join("full")).unwrap();
        fs::write(dst.path().join("full/x"), "").unwrap();
        let mut empty = MAGIC.to_vec();
        empty.push(END);
        assert!(unpack(empty.as_slice(), &dst.path().join("full")).is_err());
    }
}
