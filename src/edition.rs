//! houritsu ships in two editions of the same history, and this is where they differ: how an
//! enforcement day becomes a commit date, which branches there are, and the files of the root
//! commit. The git edition is built from the cache (`build`) and pushed to GitHub; the jj
//! edition is made from it (`jj`) and published as a release asset of houritsu.

use std::collections::BTreeMap;

use crate::fastimport::jst_midnight;
use crate::lint;

const README: &str = include_str!("../assets/README.md");
const README_JA: &str = include_str!("../assets/README.ja.md");
const AGENTS: &str = include_str!("../assets/AGENTS.md");
const AGENTS_JJ: &str = include_str!("../assets/jj/AGENTS.md");
const LICENSE: &str = include_str!("../assets/LICENSE");
// git's built-in markdown diff driver names the enclosing heading (the article) in hunk headers.
const GITATTRIBUTES: &str = "*.md diff=markdown linguist-detectable\n";

const README_NOTE_JJ: &str = "\
> **This is the jj edition**: houritsu's `main` as a jj repository. Commits before 1970 carry
> their real enforcement date, not 1970-01-02, and there is no `upcoming`. The rest of this
> README describes the git edition on GitHub; [AGENTS.md](AGENTS.md) describes this one.
";
const README_JA_NOTE_JJ: &str = "\
> **これは jj 版である**：houritsu の `main` を jj のリポジトリにしたもの。1970年より前の
> コミットは 1970-01-02 ではなく実際の施行日を日付に持ち、`upcoming` はない。以下の説明は
> GitHub の git 版のもので、この版については [AGENTS.md](AGENTS.md)（英語）にある。
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edition {
    /// `main` and `upcoming` on GitHub. GitHub and `git fsck --strict` reject negative dates,
    /// so days before 1970 are dated 1970-01-02; the real day stays in the `Enforced` trailer.
    Git,
    /// `main` only, every commit at its real enforcement day, as a colocated jj repository.
    Jj,
}

impl Edition {
    pub fn branches(self) -> &'static [&'static str] {
        match self {
            Edition::Git => &["main", "upcoming"],
            Edition::Jj => &["main"],
        }
    }

    /// The commit time of a `YYYY-MM-DD` enforcement day: 00:00 JST as a Unix time.
    pub fn time(self, day: &str) -> anyhow::Result<i64> {
        let t = jst_midnight(day)?;
        Ok(match self {
            Edition::Git => t.max(86400 - 9 * 3600), // 1970-01-02, the first midnight JST after the epoch
            Edition::Jj => t,
        })
    }

    /// Path and content of each file in the root commit; no later commit touches them.
    pub fn root_files(self) -> BTreeMap<&'static str, String> {
        let (readme, readme_ja, agents) = match self {
            Edition::Git => (README.to_string(), README_JA.to_string(), AGENTS),
            Edition::Jj => (
                after_first_paragraph(README, README_NOTE_JJ),
                after_first_paragraph(README_JA, README_JA_NOTE_JJ),
                AGENTS_JJ,
            ),
        };
        BTreeMap::from([
            ("README.md", readme),
            ("README.ja.md", readme_ja),
            ("AGENTS.md", agents.to_string()),
            ("LICENSE", LICENSE.to_string()),
            (".rumdl.toml", lint::CONFIG.to_string()),
            (".gitattributes", GITATTRIBUTES.to_string()),
        ])
    }
}

/// `text` with `note` as a paragraph after its heading and language link.
fn after_first_paragraph(text: &str, note: &str) -> String {
    let i = text
        .match_indices("\n\n")
        .nth(1)
        .expect("README has a heading and a link")
        .0
        + 2;
    format!("{}{note}\n{}", &text[..i], &text[i..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_clamps_days_before_1970() {
        assert_eq!(Edition::Git.time("2017-03-01").unwrap(), 1488294000);
        assert_eq!(Edition::Jj.time("2017-03-01").unwrap(), 1488294000);
        assert_eq!(Edition::Git.time("1960-01-01").unwrap(), 54000);
        assert_eq!(Edition::Jj.time("1960-01-01").unwrap(), -315651600);
    }

    #[test]
    fn editions_share_root_files_except_the_docs() {
        let (git, jj) = (Edition::Git.root_files(), Edition::Jj.root_files());
        assert!(git.keys().eq(jj.keys()));
        let differ: Vec<&str> = git.keys().copied().filter(|k| git[k] != jj[k]).collect();
        assert_eq!(differ, ["AGENTS.md", "README.ja.md", "README.md"]);
        assert!(jj["README.md"]
            .starts_with("# houritsu\n\n[日本語](README.ja.md)\n\n> **This is the jj edition**"));
        assert_eq!(
            jj["README.md"].replace(&format!("{README_NOTE_JJ}\n"), ""),
            README
        );
        assert!(jj["README.ja.md"].starts_with("# houritsu\n\n[English](README.md)\n\n> **これは"));
    }
}
