use std::collections::HashSet;
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;

use anyhow::bail;

pub fn run(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stderr(Stdio::inherit())
        .output()?;
    if !out.status.success() {
        bail!("git {} failed in {}", args.join(" "), dir.display());
    }
    Ok(String::from_utf8(out.stdout)?)
}

/// Starts git with its stdout piped and `input` written to its stdin by the returned thread.
pub fn spawn_stdin(
    dir: &Path,
    args: &[&str],
    input: String,
) -> anyhow::Result<(Child, JoinHandle<std::io::Result<()>>)> {
    let mut p = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = p.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    Ok((p, writer))
}

/// Like `run`, with `input` on stdin.
pub fn run_stdin(dir: &Path, args: &[&str], input: &str) -> anyhow::Result<String> {
    let (p, writer) = spawn_stdin(dir, args, input.to_string())?;
    let out = p.wait_with_output()?;
    writer.join().unwrap()?;
    if !out.status.success() {
        bail!("git {} failed in {}", args.join(" "), dir.display());
    }
    Ok(String::from_utf8(out.stdout)?)
}

/// The objects of `shas` that the repository has.
pub fn present<'a>(
    repo: &Path,
    shas: impl Iterator<Item = &'a str>,
) -> anyhow::Result<HashSet<String>> {
    let input: String = shas.map(|s| format!("{s}\n")).collect();
    let out = run_stdin(repo, &["cat-file", "--batch-check=%(objectname)"], &input)?;
    Ok(out
        .lines()
        .filter(|l| !l.ends_with(" missing"))
        .map(str::to_string)
        .collect())
}

/// Carries remotes and branch tracking over to a rebuilt repository, so pushing keeps working.
pub fn copy_remote_config(old: &Path, new: &Path) -> anyhow::Result<()> {
    if !old.join(".git").exists() {
        return Ok(());
    }
    let found = Command::new("git")
        .args(["config", "--local", "--get-regexp", r"^(remote|branch)\."])
        .current_dir(old)
        .output()?;
    for line in String::from_utf8(found.stdout)?.lines() {
        if let Some((key, value)) = line.split_once(' ') {
            run(new, &["config", "--add", key, value])?;
        }
    }
    Ok(())
}
