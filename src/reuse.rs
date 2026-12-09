//! Reusing the previous build's blobs: `rendered.json` in the cache maps each revision to the blob
//! it rendered to, valid while the revision's input key and the code version are unchanged.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use serde_json::{json, Value};
use sha1::{Digest, Sha1};

use crate::cache::Cache;
use crate::fastimport::hex;
use crate::history::Revision;
use crate::render::Counts;

const FILE: &str = "rendered.json";

/// Input key, blob sha and the unknown elements counted while rendering.
pub type Entry = (String, String, Counts);
pub type Entries = BTreeMap<String, Entry>;

/// Everything a blob or its lint result depends on. Fetch or CLI changes keep the previous renders.
const RENDER_SOURCES: [&str; 9] = [
    include_str!("render.rs"),
    include_str!("fidelity.rs"),
    include_str!("frontmatter.rs"),
    include_str!("xmltext.rs"),
    include_str!("py.rs"),
    include_str!("blob.rs"),
    include_str!("lint.rs"),
    include_str!("../assets/rumdl.toml"),
    include_str!("../Cargo.lock"),
];

pub fn code_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let mut h = Sha1::new();
        for source in RENDER_SOURCES {
            h.update(source);
            h.update([0]);
        }
        hex(&h.finalize())
    })
}

fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, String> =
                m.iter().map(|(k, v)| (k, canonical(v))).collect();
            let fields: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| format!("{}:{v}", Value::String(k.clone())))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(a) => format!(
            "[{}]",
            a.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
}

/// Changes when the revision's data file or its metadata changes.
pub fn input_key(cache: &Cache, r: &Revision) -> anyhow::Result<String> {
    let mut h = Sha1::new();
    h.update(fs::read(cache.data_path(r.revision_id()))?);
    h.update([0]);
    h.update(canonical(&json!([&*r.law_info, &r.rev])));
    if let Some(p) = &r.repeal {
        h.update(canonical(&json!([&p.date, &p.status])));
    }
    Ok(hex(&h.finalize()))
}

/// The entries of the last linted build whose blobs `repo` still has.
pub fn load(cache: &Cache, repo: &Path, version: &str) -> anyhow::Result<HashMap<String, Entry>> {
    let path = cache.root.join(FILE);
    if !path.exists() {
        return Ok(HashMap::new());
    }
    // A damaged file only costs a full render, so it must not stop the build.
    let parsed = fs::read_to_string(&path)
        .map_err(anyhow::Error::from)
        .and_then(|text| Ok(serde_json::from_str::<Value>(&text)?))
        .and_then(|doc| {
            Ok((doc["version"] == version)
                .then(|| serde_json::from_value::<HashMap<String, Entry>>(doc["entries"].clone()))
                .transpose()?)
        });
    let entries = match parsed {
        Ok(Some(entries)) => entries,
        Ok(None) => return Ok(HashMap::new()),
        Err(e) => {
            eprintln!("ignoring {}: {e:#}", path.display());
            return Ok(HashMap::new());
        }
    };
    let present = crate::git::present(repo, entries.values().map(|e| e.1.as_str()))?;
    Ok(entries
        .into_iter()
        .filter(|(_, e)| present.contains(&e.1))
        .collect())
}

pub fn save(cache: &Cache, version: &str, entries: &Entries) -> anyhow::Result<()> {
    let path = cache.root.join(FILE);
    let tmp = path.with_extension("json.tmp");
    fs::write(
        &tmp,
        serde_json::to_string(&json!({"version": version, "entries": entries}))?,
    )?;
    fs::rename(tmp, path)?;
    Ok(())
}
