# houritsu

[日本語](README.ja.md)

Every Japanese law (法令) as git history. One commit is one amending law coming into
force: `git log laws/act/415/415AC0000000057.md` is the amendment history of the Personal
Information Protection Act, and `git show <commit>` is what one amendment changed.

> **Commit SHAs are not stable.** The history is rebuilt from e-Gov's data and
> force-pushed. Refer to a law by path, enforcement date and amending law number; see
> [Limits](#limits).

## Layout

- `laws/<law type>/<first 3 characters of the ID>/<e-Gov law ID>.md`, with metadata in YAML
  frontmatter. The first 3 characters are the era and year of promulgation (`415` = 平成15年).
- Tables are HTML (merged cells kept). Figures and 様式 are links to the attachment on e-Gov,
  on a line of their own, or as an HTML link inside a sentence or a table cell. About 3 in
  10 figures have no attachment there and show `（図：e-Gov に画像なし）` instead.
- The table of contents (目次) is left out: it only repeats the headings.
- `main`: enforced revisions. `upcoming`: promulgated but not yet in force.
- Commit date = enforcement date (00:00 JST). Trailers: `Amendment-Law-Id`, `Enforced`;
  for an amending Act, also `Bill` (the Diet bill), `Bill-Submitter` (who submitted it, e.g.
  `内閣` or `神谷宗幣君外四名`) and `Bill-Url` (its text on the House of Representatives site,
  where the bill's 理由 is). `Skipped-Revision` names a revision
  e-Gov has no text for, or only an empty one; the commit's diff covers it too.
  git cannot record dates before 1970, so earlier ones are recorded as 1970-01-02; the real
  date is in the `Enforced` trailer and the frontmatter, and in the commit dates of the
  [jj edition](#jj-edition).
- An amendment whose enforcement day is not fixed yet has `enforced: "undetermined"` and
  `Enforced: undetermined`, and is the last commit on `upcoming` (dated 2117-12-31, the
  placeholder e-Gov uses). `enforcement_comment` in the frontmatter words the day as the
  amending law does (e.g. 政令で定める日); with it, an `upcoming` date is e-Gov's estimate.
- A law that e-Gov publishes only in part (抄, an excerpt) has `　抄` after the title in its
  H1, e.g. `# 会社法の施行に伴う関係法律の整備等に関する法律　抄`, and `extract: true` in the
  frontmatter. The rest of the law is not in the file, because it is not in e-Gov's data.
  A 附則 that e-Gov publishes only in part is marked the same way in its heading:
  `## 附　則（平成一九年三月三一日法律第二三号　抄）`, or `## 附　則　抄` for the law's own.
- A repealed law's file is deleted in the repealing law's commit; its history stays in
  `git log -- <file>`. The exception is a repealed law that e-Gov keeps amending (about a dozen,
  e.g. 地方法人特別税等に関する暫定措置法): its file stays, the later amendments are ordinary
  commits, and the frontmatter has `repealed:` with the repeal's `date` and `status`
  (`Repeal` or `Expire`). `main` holds the laws in force plus these.

## Limits

- **History starts around 2015, not at enactment.** e-Gov's revision data ramps up from
  about 2015 (a few hundred commits a year before, about two thousand a year from 2019), so
  a time series of commit dates measures e-Gov's coverage as much as legislation.
- **`git blame` dates the coverage, not the wording.** A law's oldest commit holds every
  line that existed before coverage began: most of 刑法 blames to its 2016 commit. Read it
  as "already there by then".
- **Many laws have little history.** About a third of laws have a single commit.
- **A law enters at its oldest e-Gov revision.** Checking out an old date shows no file for
  a law e-Gov covers only later, not its older text: about 2,800 laws at 2010-01-01 against
  9,000 now.
- **Commit SHAs are not stable, and will not become stable.** houritsu is built from
  e-Gov's data; it is not an append-only log. Every build rebuilds the whole history, and
  SHAs change when e-Gov corrects a past revision, when data arrives late and lands in the
  middle of the history (commits are ordered by enforcement date), or when a fix to the
  renderer changes the files. One change rewrites every SHA after it, so a SHA permalink on
  GitHub can break. Refer to a law by its file path (the law ID), the enforcement date and
  the amending law's number instead. These stay the same across rebuilds, except on
  `upcoming`, where an undetermined or estimated enforcement date changes when it is fixed.
  They are in each commit message (`施行日`, `改正法令`) and in the frontmatter
  (`amendment.enforced`, `amendment.law_num`). The frontmatter's `revision_id` is e-Gov's
  ID for the revision and holds the same three parts in one field:
  `<law ID>_<enforcement date>_<amending law ID>`, with zeros where e-Gov's ID names no
  amending law. It is the key to store.

## Finding a law

File names are e-Gov law IDs, which stay the same when a title changes. Search the
frontmatter by title:

```sh
git grep -l '^title: "個人情報の保護に関する法律"' -- laws
```

## Following one article

Heading depth depends on the chapters around an article, so match any depth:

```sh
git log -L '/^##*  *第十六条/,/^##*  *第十七条/:laws/act/415/415AC0000000057.md'
```

This takes the first match, the main text. For an article of a 附則, start the range at
that 附則's heading, which names its amending law: `/^## 附　則（令和二年/,/^## 附　則/`.

## jj edition

The `jj` release has `main` as a [jj](https://jj-vcs.github.io/jj/) repository in which
commits before 1970 carry their real enforcement date instead of 1970-01-02, so
`jj log -r 'author_date(before:"1900-01-01")'` lists the Meiji-era commits. It is a colocated
repository (jj on a git backend) with `main` checked out, rebuilt with every daily build, and
offered only as a download. Its commit IDs differ from this repository's.

Take the newest `houritsu-jj-<date>.tar.zst` from the release (about 190 MB) and its
`.sha256`, then:

```sh
sha256sum -c houritsu-jj-<date>.tar.zst.sha256
zstd -d --long=31 -c houritsu-jj-<date>.tar.zst | tar -x   # creates houritsu-jj/
cd houritsu-jj && jj log
```

`--long=31` is required: the archive uses a 2 GiB window, so unpacking takes about 2 GiB of
memory. It is built with jj 0.48. Plain git works in it but cannot show the dates before
1970: `git log` prints them as 1970-01-01, and `git fsck` reports them as `badDate`.

## 出典 / Source

This section states where the data comes from and what was changed. It is separate from
the licence terms in the next section.

出典：e-Gov法令検索（<https://laws.e-gov.go.jp/>）、PDL1.0（<https://www.digital.go.jp/resources/open_data/public_data_license_v1.0>）

e-Gov法令検索の法令データ（法令API v2）を [houritsu-builder](https://github.com/Kohei-Wada/houritsu-builder)（Kohei-Wada）が markdown に加工して作成。
条文の文字は変更していない（markdown のための見出し記号とエスケープ、図へのリンクを加えた）。正本は官報。改正履歴は e-Gov が提供する範囲に限る。

議案との対応：[衆議院議案データベース](https://github.com/smartnews-smri/house-of-representatives)（smartnews-smri、MIT）。議案番号と本文ページへのリンクのみ使用。

The characters of the statute text are unchanged; headings, markdown escapes and figure
links are added. This is not the official text; the official text is the 官報. Revision
history is limited to what e-Gov provides.

## License

The statute text is not copyrighted (著作権法第13条), and neither is its mechanical
conversion to markdown. You may use them without permission; CC BY 4.0 adds no
restriction on using them.

[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/) applies only to whatever in this
repository the author holds copyright or other licensable rights in. It applies to
nothing else.

If you reuse the data, a credit to houritsu (<https://github.com/Kohei-Wada/houritsu>) is
appreciated. Where no licence is needed, this is a request, not a requirement.

No warranty: this is not legal advice, and the text may be out of date or wrong. Check
e-Gov or the 官報 before relying on it.

## Lint

```sh
uvx rumdl@0.2.79 check
```
