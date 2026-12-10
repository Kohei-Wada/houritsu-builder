# houritsu: Japanese laws as git history — design

Date: 2026-10-16
Status: approved in conversation, pending spec review

## Goal

Publish every Japanese law (法令) as a git repository in which each commit is the
enforcement of one amending law. `git log` becomes the history of how the law
actually changed, `git diff` shows what an amendment changed, and tools such as a
future kokkai-cli can link a commit back to the bill and Diet debate behind it.

Prior art: [bundestag/gesetze](https://github.com/bundestag/gesetze) (German
federal law in git). [kissge/elaws-history](https://github.com/kissge/elaws-history)
snapshots the full e-Gov XML daily but has no per-amendment, human-readable history.

## Non-goals

- Rewriting or normalising statute text. The text is reproduced character for
  character; prose linters (textlint) never run on it.
- History before e-Gov's revision data starts (around 2017 for the laws sampled).
- Search, a web UI, or bill linkage. Those are separate tools that consume this data.

## Repositories

| Repository | Contents | Visibility |
| --- | --- | --- |
| `Kohei-Wada/houritsu` | Generated law markdown, README, rumdl config. Nothing else. | private until v1.0 and a terms-of-use check |
| `Kohei-Wada/houritsu-builder` | Fetch and build code, tests, this spec. | private |

Keeping the generator out of the data repository keeps `git log` in `houritsu`
purely the history of the law.

## Data source

e-Gov law API v2 (`https://laws.e-gov.go.jp/api/2`), no key required. Verified on
2026-10-16:

- `GET /laws?limit=&offset=` lists laws; `total_count` was 9,566.
- `GET /law_revisions/{law_id}` lists every revision of one law with
  `law_revision_id`, `amendment_law_id/num/title`, `amendment_promulgate_date`,
  `amendment_enforcement_date`, `current_revision_status`
  (`CurrentEnforced` / `PreviousEnforced` / `UnEnforced`) and `repeal_status`.
  The Personal Information Protection Act had 35 revisions back to 2017-03-01,
  including two scheduled for 2027 and 2028.
- `GET /law_data/{law_revision_id}?law_full_text_format=xml&response_format=json`
  returns the full text of one revision as base64 XML. The API spec marks the JSON
  responses of the full-text endpoints as provisional (試行版), so a format change there
  fails the build; the XML bulk download has no revision history, so it is no substitute.
- An amendment whose enforcement day is not fixed is dated 2117-12-30 or 2117-12-31, and
  `amendment_enforcement_comment` words the day (政令で定める日 etc.). 616 revisions have a
  comment on 2026-10-17, all `UnEnforced`; for the 580 with a real date, the date is
  e-Gov's estimate (the latest day the law allows).

Sampled size (60 random laws): mean 5.1 revisions per law (median 2,
max 52), about 49,000 revisions in total, mean 100 KiB per revision, about 4.7 GiB
of XML, mean latency 1.2 s. A full serial crawl with 1 s spacing takes about 35 h.

## Architecture

```text
e-Gov law API v2
   │  fetch   (~35 h once, then daily deltas)
   ▼
raw XML cache  ~/.cache/houritsu/   (~4.7 GiB)
   │  build   (offline, deterministic)
   ▼
markdown + git fast-import stream
   │  git fast-import
   ▼
houritsu repository  →  GitHub
```

The builder is Rust (first written in Python; the Rust port produced byte-identical
history for all 53,432 revisions and renders about 6× faster per core). It has two
commands. rumdl, pinned in `Cargo.lock`, runs in-process as a library on each rendered
revision, so the builder needs nothing but git at run time.

### fetch

1. List all laws.
2. For each law that may have changed (below), fetch its revision list and store it.
3. For each revision not yet cached, fetch the full text and store the raw response.

One file per response, so an interrupted run resumes where it stopped; laws never
fetched go first. Two workers fetch one law each; a worker waits 0.1 s between its
requests. Measured on 2026-10-17: responses take 0.1–0.2 s, so the single 1 s-spaced
client first used was ~90 % sleep; one worker at 0.1 s gave 110 revisions/min, four gave
only 175/min while e-Gov's empty-body failures rose from about 0.2 % to 1 %. Failures
are retried with exponential backoff from 2 s; revisions that still fail are recorded
and retried on the next run. Each failure is appended to `failures.jsonl` in the cache with
the time it was recorded (`at`, UTC). The file is never truncated: its 404s are what tell
build which revisions to skip. A fetch ends by logging its own failures by kind and cause,
e.g. `{"failures":{"law_data 404":61}}`, so one run's log says what failed and why. Requests carry `User-Agent: houritsu-builder/<version>` and
the builder's URL.

A run refetches a law's revision list only when it may have changed: the law is new,
the newest revision as of now or as of 2099-12-31 (`/laws?asof=`) is not in the cached
list with the same `updated`, a cached `UnEnforced` revision is due, or a full text is
missing. A 404 counts: e-Gov can list a revision days before it serves its text (22
revisions enforced 2026-11-11..24 answered 404 on 2026-11-25..27, then 200). A new amending
law found in a refetched list is looked up with `/laws?amendment_law_id=`, which lists
every law it amends, so a revision inserted mid-history is not missed. A run with
`--full` refetches every list and catches anything these checks miss; run it weekly.
Checked on 2026-10-17: both law lists take 41 s, and 0 of 8,611 cached laws were stale.
A cached full text is fetched again when its revision's `updated` in the refetched list
differs from the cached list's, so a text e-Gov corrects in place is picked up (the body's
own `updated` does not match the list's). Checked on 2026-10-18: 0 of 831 sampled
revisions had changed since the crawl.

### build

Reads only the cache and rebuilds the whole history from scratch every time. Rendering
is reused: `rendered.json` in the cache maps each revision to the blob of the last linted
build, keyed by a hash of the revision's data file and metadata (content, not mtime, so a
restored cache keeps them) and by a hash of the sources rendering depends on (blob,
render, fidelity, frontmatter, lint, the rumdl config, `Cargo.lock`) and
the rumdl version, so a fetch-only change keeps them. A revision whose key is unchanged takes its blob from the
previous repository (borrowed through git alternates, then copied in by `git repack -a`)
and is neither rendered nor linted again. A damaged `rendered.json` only costs a full
render (it is written by rename, and an unreadable one is ignored). Workers write new
blobs as loose objects, so `git fast-import` only builds trees and commits.

A law with a revision whose text a fetch failed to get (other than with 404) fails the
build, so a bad fetch keeps the published history instead of dropping the law. A
revision e-Gov answers with 404 is skipped: the next revision of that law names it in a
`Skipped-Revision` trailer, since its diff covers both (18 revisions of 5 laws on
2026-10-17). So is a revision whose text is only the title: an empty main provision without
`Extract="true"` and empty supplementary ones (20 revisions of 11 laws on 2026-11-29, each
the first of its law, so no history is cut). An excerpt, an empty
`<MainProvision Extract="true">` with 附則, is kept. Only data files up to 16 KiB are read
for this (the empty ones are under 1.3 KB): reading all of them takes 20 s.

1. Group revisions by amending law and enforcement date. One group is one commit:
   "this amending law came into force on this date and changed these files".
2. Order groups by enforcement date, then by promulgation date, then by amending law ID,
   so the order is total and stable. On one day the later promulgated amending law
   amends the text as the earlier left it, and e-Gov's current revision is the last
   promulgated: checked on 2026-11-27, this matched e-Gov in all 207 laws whose current
   revision shares its day with another; ordering by amending law ID alone missed 3.
3. Render each changed law to markdown and emit the commit through
   `git fast-import`.
4. Revisions enforced after the day of the build (JST), or with no date and status
   `UnEnforced`, go on branch `upcoming`, built on top of `main`. `main` holds enforced
   revisions only, so it never contains future-dated commits. The date decides, not the
   status, as for e-Gov's current revision: e-Gov keeps the status `UnEnforced` past the
   date for some revisions (every revision of 9 repealed laws on 2026-11-27, and the
   2026-11-26 revision of 租税特別措置法 a day later), which put the commits of their amending laws on
   `upcoming`.

A law's earliest available revision is added in the commit of its own amending law,
the same as any later revision.

A repeal is a commit like any other. e-Gov lists repealed laws, and the repeal is a
revision with status `Repeal` (or `UnEnforced` with a `repeal_status` other than
`None`) whose amending law is the repealing law and whose
enforcement date is the repeal date. That revision deletes the file in the
repealing law's commit, and `git log -- <file>` still shows the whole life of a law. Laws
repealed but kept in force for transition (`remain_in_force`) are deleted too. A repeal of a
law with no earlier revision in the data adds nothing, and any later revision of a repealed
law is ignored, even one dated the same day and ordered after the repeal (e-Gov lists it as
enforced just before the repeal; 独立行政法人国立女性教育会館法 on 2026-04-01 was the one case).

The exception is a repealed law that e-Gov keeps amending (#22; 13 laws on 2026-12-09: 9 such
as 地方法人特別税等に関する暫定措置法, repealed 2019-10-01 and amended through 令和8年法律第2号,
and 4 whose first row is already the repeal, such as 簡易生命保険法). e-Gov marks every row
after the repeal `Repeal`, so a row counts as an amendment when its amending law is not the
repeal's and its text (without whitespace) differs from the last kept row's. A law with at least
one such row keeps its file: the repeal commit writes the repeal row's text with `repealed:` in
the frontmatter (created there when it is the law's first row), and each amendment is an
ordinary commit. Other rows after the repeal are dropped. `remain_in_force` is not used: two
`Expire` laws with `remain_in_force: false` are still amended. So `main` holds the laws in force
plus these few. `verify` cannot tell such a law without every revision's text, so it takes the
file's `repealed:` as given and checks its date and status against e-Gov's first repeal row.

## Repository layout (houritsu)

```text
laws/
  act/415/415AC0000000057.md
  cabinet-order/…
  ministerial-ordinance/…
  constitution/  rule/  …
README.md
README.ja.md     # the same in Japanese
AGENTS.md        # how coding agents query the repository
LICENSE
.rumdl.toml
.gitattributes   # *.md diff=markdown: hunk headers name the enclosing article; linguist-detectable: GitHub counts Markdown in the language stats
```

- Directory: the e-Gov `law_type`, lower-kebab-cased (the first type when e-Gov lists
  several, e.g. `Act,CabinetOrder`), then the first 3 characters of the law ID: the era
  and year of promulgation (`415` = 平成15年). GitHub lists at most 1,000 files per
  directory; this keeps every directory under about 220.
- File name: the e-Gov law ID. Titles can change on amendment; the ID does not.
- No index of titles: the frontmatter carries title, kana and law number, so an index is
  derived by tools outside this repository. An index here would change with every
  retitling and mix non-law changes into `git log`. The README shows `git grep` by title.

## File format

### Frontmatter

Only values that come from the API.

```yaml
---
law_id: 415AC0000000057
law_num: 平成十五年法律第五十七号
title: 個人情報の保護に関する法律
title_kana: こじんじょうほうのほごにかんするほうりつ
abbrev: 個人情報保護法
law_type: Act
category: 憲法
revision_id: 415AC0000000057_20261001_507AC0000000070
amendment:
  law_id: 507AC0000000070
  law_num: 令和七年法律第七十号
  title: 日本学術会議法
  promulgated: 2025-06-18
  enforced: 2026-10-01
source: https://laws.e-gov.go.jp/law/415AC0000000057
---
```

An amendment not yet dated has `enforced: "undetermined"` instead of e-Gov's 2117 placeholder.
When e-Gov words the day, `enforcement_comment: 政令で定める日…` follows `enforced`.
When e-Gov publishes only part of the main provision, `extract: true` follows `revision_id`.
A repealed law that e-Gov keeps amending has, next, `repealed:` with the repeal's `date` and
`status` (`Repeal` or `Expire`, e-Gov's `repeal_status`).

Keys are stable across builds; tools may rely on them.

### Body

- The table of contents (`TOC`, in 24% of laws) is left out: it only repeats the
  headings. The fidelity check leaves out the same, from its own list, so the renderer
  dropping anything else still fails it.
- Part, chapter, section and subsection titles become headings. Articles become
  headings of the form `第一条（目的）`. Heading depth follows each law's own
  structure and always increases one level at a time (rumdl MD001).
- Paragraphs (項) become paragraphs; items (号) and sub-items become nested lists.
- Supplementary provisions (附則) and appended tables (別表) are included from the
  first version. Complex tables are first rendered as text and improved later.
- Tables are HTML `<table>`s, one `<tr>`/`<td>` per line, keeping `rowspan`/`colspan` (34% of
  tables merge cells, which markdown tables cannot express) and joining a cell's sentences
  with `<br>`. Markdown is not parsed inside, so cells are not escaped.
- A figure (`Fig`) is a one-line link to its attachment on e-Gov,
  `[name](https://laws.e-gov.go.jp/api/2/attachment/<revision_id>?src=<src>)` (served as a
  download). About 3 in 10 `Fig`s have an empty `src` in e-Gov's data; those get the line
  `（図：e-Gov に画像なし）` so the gap is visible (issue #4), and are counted. 様式・書式・注記 containers (`StyleStruct` etc.) render part by part instead of as one
  paragraph; almost all 様式 are figures.
- A figure inside a sentence or a table cell (a symbol, a drawing in a 別表; 8,300 in the
  newest revisions of 160 laws) is an HTML link, `<a href="…">name</a>`, or the mark.
- The fidelity check strips the table tags and skips the figure lines, inline links and
  marks.
- A 附則 of an amending law is headed with that law's number as e-Gov shows it,
  `## 附　則（平成一九年三月三一日法律第二三号）`, from the XML's `AmendLawNum`; the law's own
  附則 has none. Without it all 160,580 附則 headings were the same string.
- When e-Gov publishes only part of the main provision (`<MainProvision Extract="true">`, 583
  revisions of 292 laws in the history), the H1 is the title followed by `　抄`, as e-Gov
  法令検索 shows it, and the frontmatter has `extract: true`; `title` stays the title.
- A 附則 published only in part (`<SupplProvision Extract="true">`, 81,961 at main's HEAD) is
  headed `## 附　則（平成一九年三月三一日法律第二三号　抄）`, or `## 附　則　抄` without an
  `AmendLawNum`. e-Gov already ends a few `AmendLawNum` with `　抄`; those are not marked twice.
  There is no frontmatter key for it: a law has many 附則.
- Statute text is not changed: full-width digits, brackets and spacing are kept.

## Commit format

```text
個人情報の保護に関する法律等の一部を改正する法律 施行

改正法令: 令和八年法律第五十六号
公布日: 2026-07-17
施行日: 2027-01-17

変更された法令:
- 個人情報の保護に関する法律（平成十五年法律第五十七号）

Amendment-Law-Id: 508AC0000000056
Enforced: 2027-01-17
```

- The last two lines are git trailers (`git log --format='%(trailers)'`) for tools.
- `施行日` adds e-Gov's wording of the day when it has one: `施行日: 未定（政令で定める日）`,
  with `Enforced: undetermined`. Such a commit is dated 2117-12-31 and so is last on
  `upcoming`.
- An amending Act also gets `Bill: 閣法 第221回国会 第54号`, `Bill-Submitter:` (the database's
  議案提出者 without the spaces between name parts, e.g. `内閣`, `神谷宗幣君外四名`; omitted
  when empty) and `Bill-Url:` (the bill's text page on the House of Representatives site),
  matched by law number through the bill database by smartnews-smri (MIT), cached by
  `fetch`. Only the submitter and the link: the bill's 理由
  is the House's copyright (use only as the copyright act allows, no modification), so
  tools fetch it on demand. Checked 2026-10-17: 1,416 of 1,639 amending Acts match; the
  database starts around 1998, so older ones do not.
- Author and committer dates: enforcement date, 00:00 +09:00. git rejects dates before 1970
  (`git commit` refuses them; a negative time from fast-import fails `git fsck` with
  `badDate`, checked with git 2.56 on 2026-10-17), so earlier dates become 1970-01-02
  00:00 +09:00; the `Enforced` trailer and frontmatter keep the real date.
- Author: the amending law's number with an empty email (`令和八年法律第五十六号 <>`), so
  `git shortlog` groups by amending law; committer: `houritsu-builder`. No address
  implies e-Gov wrote the commit; the source is credited in the README and frontmatter.

## Quality checks

Each check runs in tests and on every build; any failure fails the build.

- **Text fidelity**: the text extracted from the XML equals the text extracted from
  the generated markdown, character for character. This enforces "never change the
  statute text".
- **rumdl** (a markdownlint-compatible linter, pinned) on every generated file, with
  the config shipped in `houritsu` so consumers can run the same check. It replaced
  markdownlint-cli2, which took 170 s against rumdl's 13 s on the Act history and found
  the same (file, rule) pairs on 417 mutated files.
- **Determinism**: two builds from the same cache produce the same final commit hash.
- **Unknown XML elements** are rendered as plain text, never dropped, and counted
  in a build report so conversion rules can be added most-frequent first.

## Tests

- Golden tests: a few real law XML fixtures (small, with tables, with many
  supplementary provisions) compared against expected markdown.
- The quality checks above, run on the fixtures.

## Rebuilds and stability

Decided 2026-11-13: houritsu is a build artifact of e-Gov data and is never append-only,
before or after v1.0. Every build rebuilds the whole history and force-pushes it.

- Commit SHAs are not stable. Three things change them: e-Gov corrects a past revision;
  data arrives late and lands in the middle of the history (commits are ordered by
  enforcement date); a renderer fix changes the files. One change rewrites every SHA
  after it, so SHA permalinks on GitHub can break.
- What stays the same across rebuilds is the file path (the law ID), the enforcement date
  and the amending law's number, except on `upcoming`, where an undetermined or estimated
  enforcement date changes when it is fixed. The README tells readers to refer to a law by
  these.
- The key to store is the frontmatter's `revision_id`: e-Gov's `law_revision_id`, copied
  as is. It holds the same three parts in one field,
  `<law ID>_<enforcement date as YYYYMMDD>_<amending law ID>`. The builder does not build
  or check that shape. Measured on the cache on 2026-11-13: all 54,197 revisions have it,
  with no duplicates, and the law ID and the date always equal the revision's `law_id` and
  `amendment_enforcement_date` (2117-12-30 or 2117-12-31 while the day is undetermined,
  where the frontmatter says `undetermined`). The third part equals `amendment_law_id` in
  51,068 revisions and is `000000000000000` in 3,129, where `amendment_law_id` is null,
  empty or the same zeros (a version with no amending law).
- README, README.ja.md, AGENTS.md and LICENSE stay in the root commit, not in a commit of
  their own at HEAD. Changing one of them changes every SHA.

## Operations

- The workflow `.github/workflows/daily.yml` runs fetch → build → push daily at 04:00 JST on
  a GitHub-hosted runner, with `fetch --full` on Sundays (JST).
- Between runs the cache lives as `pack | zstd -3 --long=31`, about 380 MB against 5 GB of
  per-file gzip, since revisions of one law share most of their text. `unpack` recompresses
  with the builder's own encoder, so files the builder wrote come back byte-identical and
  render reuse keeps working. The archive is stored as dated assets of the `cache` release
  (the newest 2 kept, each checked against its digest before older ones are deleted), with the
  Actions cache as the fast path. A run without either fails instead of crawling from scratch.
- Before storing the cache or pushing, the run checks that `main` and `upcoming` lose no more
  than 1 % of their law files against what GitHub has, so a lost or partial cache never
  replaces the published history.
- To reseed, pack a full cache on any machine and upload it to the `cache` release with its
  `.sha256`, as a new `houritsu-cache-<UTC timestamp>.tar.zst`.

## jj edition

Decided 2026-12-09: alongside the git history, the daily run publishes `main` as a
[jj](https://jj-vcs.github.io/jj/) repository in which commits before 1970 carry their real
enforcement date. git cannot: GitHub and `git fsck` reject negative dates, so the published
history records them as 1970-01-02.

- Form: jj on its git backend, colocated, with `main` checked out. It is never pushed to
  GitHub (GitHub would reject the dates); it is a release asset of houritsu only.
- `src/edition.rs` is the one place where the two editions differ: how an
  enforcement day becomes a commit date (clamped to 1970-01-02 or real), the branches (`main`
  and `upcoming`, or `main` only), and the files of the root commit. `build` writes the git
  edition with it; `src/jj.rs` makes the jj edition from a built git edition with it.
- Root files: the jj edition has its own AGENTS.md (`assets/jj/AGENTS.md`: real dates, no
  `upcoming`, jj recipes), and its READMEs are the git edition's with a note after the
  heading that they describe the git edition. The other root files are the same.
- `houritsu-builder jj-edition --from <houritsu> --out <dir>` writes the git side. It reads
  the commits of the jj edition's branches with one `git cat-file --batch` and imports only
  commits with `git fast-import`: each sets the root tree to the original tree ID, with the
  trees and blobs borrowed from the source through alternates, then puts the jj edition's
  root files over it, and the result is repacked on its own. Author and committer keep their
  names and get the `Enforced` trailer's day at 00:00 +09:00; a commit without a dated
  trailer (the root commit) takes the next one's, as in the published history. It checks
  with `git diff-tree --stdin` that every tree differs from the source's only in the root
  files the editions do not share. Replaying commits through the jj CLI took 45 min; on
  thor this takes about 4 s, and `jj git init --colocate` 0.4 s.
- In Rust, not a Python script in CI, because it is a small piece of the same git plumbing as
  `build` (`fastimport`, alternates, repack) and is tested the same way.
- jj is pinned to an exact release binary (0.48.0) with its sha256 in the workflow.
- Archive: `tar | zstd -19 --long=31` of the whole directory, working copy included (about
  190 MB, 31 s on thor's 32 threads). The run unpacks it again and checks that jj shows as many
  commits before 1970 as `jj-edition` wrote and that the working copy is clean.
- Release: tag `jj` on houritsu, dated assets `houritsu-jj-<UTC timestamp>.tar.zst` with a
  `.sha256`, new names only, the newest 2 kept, as for the cache. houritsu's `main` is
  force-pushed, so after each upload the tag is moved to the `main` commit the archive was
  built from; a tag left on an old commit would keep that whole old history alive. The
  upload uses the `HOURITSU_RELEASE_TOKEN` secret (a fine-grained token with contents:write
  on houritsu) and is skipped with a notice when the secret is empty or the run is a dry
  run.
- The jj steps run after the push, so a failure there cannot stop the cache store or the
  push; it still fails the run, so it gets noticed.

## Milestones

1. Builder with fetch; start the full crawl in the background.
2. Build for Acts (法律) only from the partial cache, with all quality checks green;
   push to private `houritsu`.
3. Extend the build to all law types.
4. Daily timer.
5. Before going public: check the e-Gov terms of use (attribution, disclaimer that
   the official text is the 官報).
   Checked 2026-10-17: e-Gov 法令検索 content is under PDL1.0 (CC BY 4.0 compatible;
   https://laws.e-gov.go.jp/terms/). It requires a source line, a statement that the data
   was edited and by whom, and not presenting the result as made by the government. The
   README carries the source line in e-Gov's format, the edit statement, and the 官報
   disclaimer. PDL1.0 is a site's terms, not a license for others to apply, so houritsu
   is offered under CC BY 4.0, which §1.7 allows (issue #9), with a LICENSE and a
   no-warranty note; the builder is MIT. Statute text itself is not copyrighted (著作権法第13条).
   Scope narrowed 2026-11-13 (houritsu issue #1): the statute text and its mechanical
   conversion are free to use, CC BY 4.0 covers only what the author holds licensable
   rights in (the LICENSE takes no position on whether anything is), the source line is
   kept apart from the licence terms, and credit is a request.

## Open questions

- How far back revision history goes for older laws. The sample suggests 2017.
- Whether some laws exceed GitHub's file-size limits (largest sampled: 812 KiB of
  XML, well under).
