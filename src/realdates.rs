//! History for the jj edition: houritsu's `main` with every commit dated by its real enforcement
//! day. The published history records days before 1970 as 1970-01-02, because GitHub and
//! `git fsck --strict` reject negative dates; `git fast-import` writes them and jj shows them.
//! Trees and messages stay the same, so the new repository borrows every tree and blob from
//! the old one and only the commits are imported.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context};

use crate::fastimport::jst_midnight_unclamped;
use crate::git;

#[derive(Debug, serde::Serialize)]
pub struct Stats {
    pub commits: usize,
    pub before_1970: usize,
    pub oldest: String,
}

struct Raw {
    tree: String,
    parents: Vec<String>,
    author: String,
    committer: String,
    message: Vec<u8>,
}

/// `Name <email>` of an `author`/`committer` header value, without its time and zone.
fn ident(value: &str) -> anyhow::Result<&str> {
    let mut parts = value.rsplitn(3, ' ');
    let (_, _, ident) = (parts.next(), parts.next(), parts.next());
    ident.context(format!("bad identity {value:?}"))
}

fn parse(oid: &str, body: &[u8]) -> anyhow::Result<Raw> {
    let split = body
        .windows(2)
        .position(|w| w == b"\n\n")
        .map_or(body.len(), |i| i + 2);
    let head = std::str::from_utf8(&body[..split]).context("commit header is not UTF-8")?;
    let mut raw = Raw {
        tree: String::new(),
        parents: vec![],
        author: String::new(),
        committer: String::new(),
        message: body[split..].to_vec(),
    };
    for line in head.lines().filter(|l| !l.is_empty()) {
        match line.split_once(' ') {
            Some(("tree", v)) => raw.tree = v.to_string(),
            Some(("parent", v)) => raw.parents.push(v.to_string()),
            Some(("author", v)) => raw.author = v.to_string(),
            Some(("committer", v)) => raw.committer = v.to_string(),
            _ => bail!("commit {oid} has a header the import does not keep: {line:?}"),
        }
    }
    ensure!(
        !raw.tree.is_empty() && !raw.author.is_empty() && !raw.committer.is_empty(),
        "commit {oid} misses tree, author or committer"
    );
    Ok(raw)
}

/// The day of a commit's `Enforced` trailer, when it names one (not `unknown` or `undetermined`).
fn enforced(message: &[u8]) -> Option<i64> {
    String::from_utf8_lossy(message)
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("Enforced: "))
        .filter(|d| d.len() == 10)
        .and_then(|d| jst_midnight_unclamped(d).ok())
}

/// The commits of `main`, oldest first, read with one `git cat-file --batch`.
fn read_main(repo: &Path) -> anyhow::Result<Vec<(String, Raw)>> {
    let oids = git::run(repo, &["rev-list", "--reverse", "--topo-order", "main"])?;
    let mut p = Command::new("git")
        .args(["cat-file", "--batch"])
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = p.stdin.take().unwrap();
    let input = oids.clone();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut out = BufReader::new(p.stdout.take().unwrap());
    let mut commits = vec![];
    for oid in oids.lines() {
        let mut header = String::new();
        out.read_line(&mut header)?;
        let fields: Vec<&str> = header.split_whitespace().collect();
        let [got, "commit", size] = fields[..] else {
            bail!("unexpected cat-file output {header:?}");
        };
        ensure!(got == oid, "cat-file returned {got} for {oid}");
        let mut body = vec![0; size.parse()?];
        out.read_exact(&mut body)?;
        out.read_exact(&mut [0])?;
        commits.push((oid.to_string(), parse(oid, &body)?));
    }
    writer.join().unwrap()?;
    ensure!(p.wait()?.success(), "git cat-file failed");
    Ok(commits)
}

/// Dates of `commits`: the `Enforced` day at 00:00 JST, else that of the nearest later commit
/// that has one (the root commit takes the first law's date, as in the published history),
/// else `None` to keep the commit's own.
fn dates(commits: &[(String, Raw)]) -> Vec<Option<i64>> {
    let mut next = None;
    let mut out: Vec<Option<i64>> = commits
        .iter()
        .rev()
        .map(|(_, c)| {
            next = enforced(&c.message).or(next);
            next
        })
        .collect();
    out.reverse();
    out
}

fn stream(
    commits: &[(String, Raw)],
    dates: &[Option<i64>],
    mut w: impl Write,
) -> anyhow::Result<()> {
    let mut marks: HashMap<&str, usize> = HashMap::new();
    for (i, ((oid, c), date)) in commits.iter().zip(dates).enumerate() {
        let mark = i + 1;
        writeln!(w, "commit refs/heads/main\nmark :{mark}")?;
        for (key, value) in [("author", &c.author), ("committer", &c.committer)] {
            match date {
                Some(ts) => writeln!(w, "{key} {} {ts} +0900", ident(value)?)?,
                None => writeln!(w, "{key} {value}")?,
            }
        }
        writeln!(w, "data {}", c.message.len())?;
        w.write_all(&c.message)?;
        writeln!(w)?;
        for (j, parent) in c.parents.iter().enumerate() {
            let m = marks
                .get(parent.as_str())
                .context(format!("parent {parent} of {oid} not imported yet"))?;
            writeln!(w, "{} :{m}", if j == 0 { "from" } else { "merge" })?;
        }
        writeln!(w, "M 040000 {} \"\"\n", c.tree)?;
        marks.insert(oid, mark);
    }
    writeln!(w, "done")?;
    Ok(())
}

/// Writes `out` as a git repository whose `main` is `from`'s `main` with real dates, packed on
/// its own and checked out. The trees of both `main`s must be equal, commit for commit.
pub fn real_dates(from: &Path, out: &Path) -> anyhow::Result<Stats> {
    if out.exists() && fs::read_dir(out)?.next().is_some() {
        bail!("{} is not empty", out.display());
    }
    let commits = read_main(from)?;
    let dates = dates(&commits);
    fs::create_dir_all(out)?;
    git::run(out, &["init", "-q", "-b", "main"])?;
    let alternates = out.join(".git/objects/info/alternates");
    fs::write(
        &alternates,
        format!(
            "{}\n",
            fs::canonicalize(from.join(".git/objects"))?.display()
        ),
    )?;
    let mut proc = Command::new("git")
        .args(["fast-import", "--quiet", "--done"])
        .current_dir(out)
        .stdin(Stdio::piped())
        .spawn()?;
    let result = stream(&commits, &dates, BufWriter::new(proc.stdin.take().unwrap()));
    if result.is_err() {
        let _ = proc.kill();
    }
    let status = proc.wait()?;
    result?;
    ensure!(status.success(), "git fast-import failed");
    git::run(out, &["repack", "-adq"])?;
    fs::remove_file(&alternates)?;
    git::run(out, &["reset", "-q", "--hard", "main"])?;

    let trees = |repo: &Path| git::run(repo, &["log", "--format=%T", "main"]);
    ensure!(
        trees(from)? == trees(out)?,
        "the trees of main differ from {}",
        from.display()
    );
    let days: Vec<i64> = dates.iter().flatten().copied().collect();
    let oldest = days.iter().min().map_or(String::new(), |ts| {
        let (y, m, d) = civil_from_days((ts + 9 * 3600).div_euclid(86400));
        format!("{y:04}-{m:02}-{d:02}")
    });
    Ok(Stats {
        commits: commits.len(),
        before_1970: days.iter().filter(|&&ts| ts < 0).count(),
        oldest,
    })
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fastimport::{Commit, Stream};
    use std::collections::BTreeMap;

    fn git(repo: &Path, args: &[&str]) -> String {
        crate::git::run(repo, args).unwrap()
    }

    fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// A published-style history: dates before 1970 clamped, the real day in the trailer.
    fn source(dir: &Path) {
        git(dir, &["init", "-q", "-b", "main"]);
        let mut buf = Vec::new();
        let mut s = Stream::new(&mut buf);
        let commits = [
            ("1872-11-09", "リポジトリの初期化\n", ""),
            (
                "1872-11-09",
                "改暦\n\nEnforced: 1872-11-09\n",
                "明治五年太政官布告第三百三十七号",
            ),
            (
                "1960-01-01",
                "改正\n\nEnforced: 1960-01-01\n",
                "昭和三十四年法律第一号",
            ),
            (
                "2017-03-01",
                "改正\n\nEnforced: 2017-03-01\n",
                "平成二十八年法律第一号",
            ),
        ];
        for (i, (date, message, author)) in commits.iter().enumerate() {
            s.commit(Commit {
                ref_: "refs/heads/main",
                date,
                message,
                files: files(&[("laws/a.md", &format!("版{i}\n"))]),
                author: Some(author),
                ..Default::default()
            })
            .unwrap();
        }
        s.commit(Commit {
            ref_: "refs/heads/upcoming",
            date: "2027-01-01",
            message: "未施行\n\nEnforced: 2027-01-01\n",
            files: files(&[("laws/a.md", "未来\n")]),
            from_ref: Some("refs/heads/main"),
            ..Default::default()
        })
        .unwrap();
        s.done().unwrap();
        let mut p = Command::new("git")
            .args(["fast-import", "--quiet", "--done"])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        p.stdin.take().unwrap().write_all(&buf).unwrap();
        assert!(p.wait().unwrap().success());
        git(dir, &["repack", "-adq"]);
    }

    #[test]
    fn redates_main_and_keeps_trees() {
        let d = tempfile::tempdir().unwrap();
        let (src, out) = (d.path().join("src"), d.path().join("out"));
        fs::create_dir(&src).unwrap();
        source(&src);
        let stats = real_dates(&src, &out).unwrap();
        assert_eq!(
            (stats.commits, stats.before_1970, stats.oldest.as_str()),
            (4, 3, "1872-11-09")
        );
        // git's own date formats show nothing for negative dates; the raw headers keep them
        let raw = git(&out, &["log", "--format=raw", "main"]);
        assert_eq!(
            raw.lines()
                .filter(|l| l.starts_with("author ") || l.starts_with("committer "))
                .collect::<Vec<_>>(),
            [
                "author 平成二十八年法律第一号 <> 1488294000 +0900",
                "committer houritsu-builder <houritsu-builder@users.noreply.github.com> 1488294000 +0900",
                "author 昭和三十四年法律第一号 <> -315651600 +0900",
                "committer houritsu-builder <houritsu-builder@users.noreply.github.com> -315651600 +0900",
                "author 明治五年太政官布告第三百三十七号 <> -3065590800 +0900",
                "committer houritsu-builder <houritsu-builder@users.noreply.github.com> -3065590800 +0900",
                "author houritsu-builder <houritsu-builder@users.noreply.github.com> -3065590800 +0900",
                "committer houritsu-builder <houritsu-builder@users.noreply.github.com> -3065590800 +0900",
            ]
        );
        assert_eq!(
            git(&src, &["log", "--format=%T%n%B", "main"]),
            git(&out, &["log", "--format=%T%n%B", "main"])
        );
        assert_eq!(
            git(&out, &["branch", "--format=%(refname)"]),
            "refs/heads/main\n"
        );
        assert!(!out.join(".git/objects/info/alternates").exists());
        assert_eq!(fs::read_to_string(out.join("laws/a.md")).unwrap(), "版3\n");
        assert_eq!(git(&out, &["status", "--porcelain"]), "");
        fs::remove_dir_all(&src).unwrap();
        git(&out, &["fsck", "--connectivity-only"]);
    }

    #[test]
    fn refuses_a_non_empty_out() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("x"), "").unwrap();
        assert!(real_dates(d.path(), d.path()).is_err());
    }

    #[test]
    fn enforced_needs_a_day() {
        assert_eq!(enforced(b"a\n\nEnforced: 1872-11-09\n"), Some(-3065590800));
        assert_eq!(enforced(b"a\n\nEnforced: unknown\n"), None);
        assert_eq!(enforced(b"a\n\nEnforced: undetermined\n"), None);
        assert_eq!(enforced(b"a\n"), None);
    }

    #[test]
    fn civil_from_days_inverts_jst_midnight() {
        for date in ["1872-11-09", "1960-01-01", "1970-01-01", "2024-02-29"] {
            let ts = jst_midnight_unclamped(date).unwrap();
            let (y, m, d) = civil_from_days((ts + 9 * 3600).div_euclid(86400));
            assert_eq!(format!("{y:04}-{m:02}-{d:02}"), date);
        }
    }
}
