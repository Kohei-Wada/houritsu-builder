//! The jj edition (see `edition`), made from a built git edition. Trees, blobs and messages are
//! the git edition's, so the new repository borrows them from the old one and imports only the
//! commits, each with its real date and the jj edition's root files over the borrowed tree.
//! git's own date formats cannot show the dates before 1970; `git fast-import` writes them and
//! jj shows them.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context};

use crate::edition::Edition;
use crate::git;

const EDITION: Edition = Edition::Jj;

#[derive(Debug, serde::Serialize)]
pub struct Stats {
    pub commits: usize,
    pub before_1970: usize,
    pub oldest: String,
}

/// A branch and the source commit it points at.
type Tip = (&'static str, String);
/// Source commits with their IDs.
type Commits = Vec<(String, Raw)>;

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
        .and_then(|d| EDITION.time(d).ok())
}

/// The commits of the jj edition's branches, oldest first, read with one `git cat-file --batch`,
/// and the commit each branch points at.
fn read(repo: &Path) -> anyhow::Result<(Commits, Vec<Tip>)> {
    let branches = EDITION.branches();
    let oids = git::run(
        repo,
        &[&["rev-list", "--reverse", "--topo-order"], branches].concat(),
    )?;
    let tips = branches
        .iter()
        .map(|b| Ok((*b, git::run(repo, &["rev-parse", b])?.trim().to_string())))
        .collect::<anyhow::Result<_>>()?;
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
    Ok((commits, tips))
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
    tips: &[Tip],
    mut w: impl Write,
) -> anyhow::Result<()> {
    let root_files = EDITION.root_files();
    for (i, text) in root_files.values().enumerate() {
        writeln!(w, "blob\nmark :{}\ndata {}", i + 1, text.len())?;
        w.write_all(text.as_bytes())?;
        writeln!(w)?;
    }
    let mut marks: HashMap<&str, usize> = HashMap::new();
    for (i, ((oid, c), date)) in commits.iter().zip(dates).enumerate() {
        let mark = root_files.len() + i + 1;
        writeln!(w, "commit refs/heads/{}\nmark :{mark}", tips[0].0)?;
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
        writeln!(w, "M 040000 {} \"\"", c.tree)?;
        for (j, path) in root_files.keys().enumerate() {
            writeln!(w, "M 100644 :{} {path}", j + 1)?;
        }
        writeln!(w)?;
        marks.insert(oid, mark);
    }
    for (branch, tip) in tips {
        writeln!(
            w,
            "reset refs/heads/{branch}\nfrom :{}\n",
            marks[tip.as_str()]
        )?;
    }
    writeln!(w, "done")?;
    Ok(())
}

/// Checks that each new tree differs from its source tree only in root files the editions do
/// not share. Both trees must be readable in `repo`.
fn check_trees(repo: &Path, pairs: &[(&str, &str)]) -> anyhow::Result<()> {
    let (git_files, jj_files) = (Edition::Git.root_files(), EDITION.root_files());
    let own: BTreeSet<&str> = jj_files
        .iter()
        .filter(|(path, text)| git_files.get(*path) != Some(text))
        .map(|(path, _)| *path)
        .collect();
    let input: String = pairs.iter().map(|(a, b)| format!("{a} {b}\n")).collect();
    let out = git::run_stdin(repo, &["diff-tree", "--stdin", "--name-only"], &input)?;
    let (mut pair, mut checked) = ("", 0);
    for line in out.lines() {
        if line.len() == 81 && line.as_bytes()[40] == b' ' {
            (pair, checked) = (line, checked + 1);
        } else {
            ensure!(
                own.contains(line),
                "{line} differs between the trees {pair}"
            );
        }
    }
    ensure!(
        checked == pairs.len(),
        "git diff-tree checked {checked} of {} trees",
        pairs.len()
    );
    Ok(())
}

/// Writes `out` as a git repository with the jj edition's branches, made from the git edition in
/// `from`, packed on its own and checked out.
pub fn build(from: &Path, out: &Path) -> anyhow::Result<Stats> {
    if out.exists() && fs::read_dir(out)?.next().is_some() {
        bail!("{} is not empty", out.display());
    }
    let (commits, tips) = read(from)?;
    let dates = dates(&commits);
    fs::create_dir_all(out)?;
    git::run(out, &["init", "-q", "-b", tips[0].0])?;
    let alternates = out.join(".git/objects/info/alternates");
    fs::write(
        &alternates,
        format!(
            "{}\n",
            fs::canonicalize(from.join(".git/objects"))?.display()
        ),
    )?;
    let marks_file = fs::canonicalize(out)?.join(".git/houritsu-marks");
    let mut proc = Command::new("git")
        .args(["fast-import", "--quiet", "--done"])
        .arg(format!("--export-marks={}", marks_file.display()))
        .current_dir(out)
        .stdin(Stdio::piped())
        .spawn()?;
    let result = stream(
        &commits,
        &dates,
        &tips,
        BufWriter::new(proc.stdin.take().unwrap()),
    );
    if result.is_err() {
        let _ = proc.kill();
    }
    let status = proc.wait()?;
    result?;
    ensure!(status.success(), "git fast-import failed");

    let marks = fs::read_to_string(&marks_file)?;
    fs::remove_file(&marks_file)?;
    let marks: HashMap<&str, &str> = marks.lines().filter_map(|l| l.split_once(' ')).collect();
    let query: String = (0..commits.len())
        .map(|i| {
            let mark = format!(":{}", EDITION.root_files().len() + i + 1);
            Ok(format!(
                "{}^{{tree}}\n",
                marks.get(mark.as_str()).context("mark not exported")?
            ))
        })
        .collect::<anyhow::Result<_>>()?;
    let new_trees = git::run_stdin(out, &["cat-file", "--batch-check=%(objectname)"], &query)?;
    let pairs: Vec<(&str, &str)> = commits
        .iter()
        .map(|(_, c)| c.tree.as_str())
        .zip(new_trees.lines())
        .collect();
    check_trees(out, &pairs)?;
    git::run(out, &["repack", "-adq"])?;
    fs::remove_file(&alternates)?;
    git::run(out, &["reset", "-q", "--hard", tips[0].0])?;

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
        let mut s = Stream::new(&mut buf, Edition::Git);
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
            let files = match i {
                0 => Edition::Git
                    .root_files()
                    .into_iter()
                    .map(|(path, text)| (path.to_string(), text))
                    .collect(),
                _ => files(&[("laws/a.md", &format!("版{i}\n"))]),
            };
            s.commit(Commit {
                ref_: "refs/heads/main",
                date,
                message,
                files,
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
    fn redates_main_and_swaps_root_files() {
        let d = tempfile::tempdir().unwrap();
        let (src, out) = (d.path().join("src"), d.path().join("out"));
        fs::create_dir(&src).unwrap();
        source(&src);
        let stats = build(&src, &out).unwrap();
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
            git(&src, &["log", "--format=%B", "main"]),
            git(&out, &["log", "--format=%B", "main"])
        );
        for i in 0..3 {
            let laws = format!("main~{i}:laws");
            assert_eq!(
                git(&src, &["rev-parse", &laws]),
                git(&out, &["rev-parse", &laws])
            );
        }
        for (path, text) in EDITION.root_files() {
            assert_eq!(fs::read_to_string(out.join(path)).unwrap(), text);
            assert_eq!(git(&out, &["show", &format!("main~3:{path}")]), text);
        }
        assert_eq!(
            git(&out, &["ls-tree", "--name-only", "main~3"]),
            git(&src, &["ls-tree", "--name-only", "main~3"])
        );
        assert!(!out.join(".git/houritsu-marks").exists());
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
        assert!(build(d.path(), d.path()).is_err());
    }

    #[test]
    fn check_trees_allows_only_the_editions_own_root_files() {
        let d = tempfile::tempdir().unwrap();
        let src = d.path().join("src");
        fs::create_dir(&src).unwrap();
        source(&src);
        let tree = |rev: &str| git(&src, &["rev-parse", &format!("{rev}^{{tree}}")]);
        let (a, b) = (tree("main~1"), tree("main"));
        check_trees(&src, &[(a.trim(), a.trim())]).unwrap();
        let err = check_trees(&src, &[(a.trim(), b.trim())]).unwrap_err();
        assert!(err.to_string().starts_with("laws differs"), "{err}");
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
            let ts = EDITION.time(date).unwrap();
            let (y, m, d) = civil_from_days((ts + 9 * 3600).div_euclid(86400));
            assert_eq!(format!("{y:04}-{m:02}-{d:02}"), date);
        }
    }
}
