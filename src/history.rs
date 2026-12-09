use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;

use base64::Engine;
use rayon::prelude::*;
use serde_json::Value;

use crate::bills::Bills;
use crate::cache::Cache;
use crate::frontmatter::undetermined;
use crate::py::{or_str, truthy};
use crate::render::{is_extract, law_body, parse};
use crate::xmltext::{elements, tag};

pub fn kebab(law_type: &str) -> String {
    let mut out = String::new();
    for (i, c) in law_type.chars().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            out.push('-');
        }
        out.extend(c.to_lowercase());
    }
    out
}

fn as_str(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

#[derive(Clone, Debug)]
pub struct Revision {
    pub law_id: String,
    pub law_num: String,
    pub law_type: String,
    pub law_info: Arc<Value>,
    pub rev: Value,
    /// Earlier revisions e-Gov has no text for, or an empty one, so this revision's diff covers
    /// them too.
    pub skipped: Vec<String>,
    /// A repealed revision's text without whitespace, to tell an amendment after the repeal from
    /// a duplicate of it.
    pub body: Option<String>,
    /// Set on the revisions of a repealed law that e-Gov keeps amending: its file stays.
    pub repeal: Option<Repeal>,
}

/// The repeal of a law whose file is kept, written to its frontmatter as `repealed:`.
#[derive(Clone, Debug, PartialEq)]
pub struct Repeal {
    pub revision_id: String,
    pub date: String,
    /// e-Gov's `repeal_status`: `Repeal` or `Expire`.
    pub status: String,
}

impl Repeal {
    fn of(r: &Revision) -> Repeal {
        Repeal {
            revision_id: r.revision_id().to_string(),
            date: or_str(r.enforced(), or_str(r.promulgated(), "")).to_string(),
            status: match as_str(r.rev.get("repeal_status")) {
                Some(s) if !s.is_empty() && s != "None" => s,
                _ => "Repeal",
            }
            .to_string(),
        }
    }
}

/// The repeal of the law `law_revisions` lists, the first repealed revision in order.
pub fn first_repeal(law_info: &Value, revisions: &[Value]) -> Option<Repeal> {
    let info = Arc::new(law_info.clone());
    let mut revs: Vec<Revision> = revisions
        .iter()
        .map(|rev| Revision {
            law_id: as_str(info.get("law_id")).unwrap_or_default().to_string(),
            law_num: String::new(),
            law_type: String::new(),
            law_info: info.clone(),
            rev: rev.clone(),
            skipped: vec![],
            body: None,
            repeal: None,
        })
        .collect();
    revs.sort_by_cached_key(order);
    revs.iter().find(|r| r.repealed()).map(Repeal::of)
}

impl Revision {
    pub fn revision_id(&self) -> &str {
        self.rev["law_revision_id"].as_str().unwrap_or_default()
    }

    pub fn title(&self) -> &str {
        as_str(truthy(self.rev.get("law_title"))).unwrap_or(&self.law_id)
    }

    pub fn amendment_law_id(&self) -> &str {
        as_str(truthy(self.rev.get("amendment_law_id"))).unwrap_or(&self.law_id)
    }

    pub fn enforced(&self) -> Option<&str> {
        as_str(self.rev.get("amendment_enforcement_date"))
    }

    pub fn promulgated(&self) -> Option<&str> {
        as_str(self.rev.get("amendment_promulgate_date"))
    }

    /// Not in force on `today`. By date, as e-Gov picks a law's current revision: its status
    /// can stay `UnEnforced` long after the date (every revision of some repealed laws).
    pub fn upcoming(&self, today: &str) -> bool {
        match self.enforced().filter(|d| !d.is_empty()) {
            Some(d) => d > today,
            None => self.status() == Some("UnEnforced"),
        }
    }

    pub fn repealed(&self) -> bool {
        self.status() == Some("Repeal")
            || as_str(self.rev.get("repeal_status")).is_some_and(|s| !s.is_empty() && s != "None")
    }

    /// Deletes the law's file: a repeal of a law e-Gov does not amend afterwards.
    pub fn deletes(&self) -> bool {
        self.repealed() && self.repeal.is_none()
    }

    /// The revision that repeals the law, not one amending it after the repeal.
    pub fn is_the_repeal(&self) -> bool {
        self.repealed()
            && self
                .repeal
                .as_ref()
                .is_none_or(|p| p.revision_id == self.revision_id())
    }

    fn status(&self) -> Option<&str> {
        as_str(self.rev.get("current_revision_status"))
    }

    pub fn path(&self) -> String {
        let first = self.law_type.split(',').next().unwrap_or_default();
        let shard: String = self.law_id.chars().take(3).collect();
        format!("laws/{}/{shard}/{}.md", kebab(first), self.law_id)
    }
}

pub struct Group {
    pub amendment_law_id: String,
    pub enforced: Option<String>,
    pub revisions: Vec<Revision>,
}

impl Group {
    pub fn upcoming(&self, today: &str) -> bool {
        self.revisions.iter().any(|r| r.upcoming(today))
    }

    pub fn commit_date(&self) -> String {
        or_str(
            self.enforced.as_deref(),
            or_str(self.revisions[0].promulgated(), "1970-01-02"),
        )
        .to_string()
    }

    pub fn author(&self) -> String {
        let first = &self.revisions[0];
        match as_str(truthy(first.rev.get("amendment_law_num"))) {
            Some(num) => num.to_string(),
            None if first.amendment_law_id() == first.law_id => first.law_num.clone(),
            None => first.amendment_law_id().to_string(),
        }
    }

    pub fn message(&self, bills: &Bills) -> String {
        let first = &self.revisions[0];
        let rev = &first.rev;
        let title = or_str(as_str(rev.get("amendment_law_title")), first.title());
        let mut lines = vec![
            format!("{title} 施行"),
            String::new(),
            format!(
                "改正法令: {}",
                or_str(as_str(rev.get("amendment_law_num")), "不明")
            ),
            format!(
                "公布日: {}",
                or_str(as_str(rev.get("amendment_promulgate_date")), "不明")
            ),
            format!(
                "施行日: {}{}",
                match self.enforced.as_deref() {
                    Some(d) if !d.is_empty() && !undetermined(d) => d,
                    _ => "未定",
                },
                as_str(truthy(rev.get("amendment_enforcement_comment")))
                    .map_or(String::new(), |c| format!("（{c}）"))
            ),
            String::new(),
            "変更された法令:".to_string(),
        ];
        for r in &self.revisions {
            lines.push(format!(
                "- {}（{}）{}",
                r.title(),
                r.law_num,
                if r.is_the_repeal() {
                    "（廃止）"
                } else {
                    ""
                }
            ));
        }
        lines.push(String::new());
        lines.push(format!("Amendment-Law-Id: {}", self.amendment_law_id));
        lines.push(format!(
            "Enforced: {}",
            match self.enforced.as_deref() {
                Some(d) if undetermined(d) => "undetermined",
                d => or_str(d, "unknown"),
            }
        ));
        for r in &self.revisions {
            for s in &r.skipped {
                lines.push(format!("Skipped-Revision: {s}"));
            }
        }
        if let Some(bill) = bills.for_law(&self.amendment_law_id) {
            lines.push(format!(
                "Bill: {} 第{}回国会 第{}号",
                bill.kind, bill.session, bill.number
            ));
            if !bill.submitter.is_empty() {
                lines.push(format!("Bill-Submitter: {}", bill.submitter));
            }
            if !bill.url.is_empty() {
                lines.push(format!("Bill-Url: {}", bill.url));
            }
        }
        lines.join("\n") + "\n"
    }
}

pub struct Loaded {
    pub revisions: Vec<Revision>,
    pub excluded: Vec<String>,
    pub skipped: Vec<String>,
}

pub fn load_revisions(cache: &Cache, law_type: Option<&str>) -> anyhow::Result<Loaded> {
    let mut loaded = Loaded {
        revisions: vec![],
        excluded: vec![],
        skipped: vec![],
    };
    let not_found = cache.not_found()?;
    for path in cache.revision_files()? {
        let mut doc = cache.read(&path)?;
        let info = Arc::new(doc["law_info"].take());
        if let Some(t) = law_type.filter(|t| !t.is_empty()) {
            if as_str(info.get("law_type")) != Some(t) {
                continue;
            }
        }
        let law_id = info["law_id"].as_str().unwrap_or_default().to_string();
        let law_num = or_str(as_str(info.get("law_num")), "").to_string();
        let revs: Vec<Revision> = match doc["revisions"].take() {
            Value::Array(a) => a,
            _ => vec![],
        }
        .into_iter()
        .map(|r| Revision {
            law_id: law_id.clone(),
            law_num: law_num.clone(),
            law_type: as_str(truthy(r.get("law_type")).or(info.get("law_type")))
                .unwrap_or_default()
                .to_string(),
            law_info: info.clone(),
            rev: r,
            skipped: vec![],
            body: None,
            repeal: None,
        })
        .collect();
        if revs.is_empty() {
            continue;
        }
        let missing: HashSet<String> = revs
            .iter()
            .filter(|r| !r.repealed() && !cache.data_path(r.revision_id()).exists())
            .map(|r| r.revision_id().to_string())
            .collect();
        if missing.iter().any(|m| !not_found.contains(m)) {
            loaded.excluded.push(law_id);
            continue;
        }
        let empty: HashSet<String> = revs
            .par_iter()
            .filter(|r| !r.repealed() && !missing.contains(r.revision_id()))
            .filter(|r| empty_text(cache, r.revision_id()))
            .map(|r| r.revision_id().to_string())
            .collect();
        let mut revs = revs;
        revs.par_iter_mut()
            .filter(|r| r.repealed())
            .for_each(|r| r.body = body(cache, r.revision_id()));
        revs.sort_by_cached_key(order);
        let mut pending = vec![];
        for mut r in revs {
            if missing.contains(r.revision_id()) || empty.contains(r.revision_id()) {
                loaded.skipped.push(r.revision_id().to_string());
                pending.push(r.revision_id().to_string());
            } else {
                r.skipped = std::mem::take(&mut pending);
                loaded.revisions.push(r);
            }
        }
    }
    Ok(loaded)
}

/// The XML of a revision's `law_full_text`, if it has one that decodes.
fn full_text(cache: &Cache, revision_id: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Data {
        law_full_text: Option<String>,
    }
    let raw = cache.read_raw(&cache.data_path(revision_id)).ok()?;
    let text = serde_json::from_slice::<Data>(&raw).ok()?.law_full_text?;
    let engine = &base64::engine::general_purpose::STANDARD;
    let bytes = engine
        .decode(&text)
        .or_else(|_| engine.decode(text.split_ascii_whitespace().collect::<String>()))
        .ok()?;
    let xml = String::from_utf8(bytes).ok()?;
    if let Some(stripped) = xml.strip_prefix('\u{feff}') {
        return Some(stripped.to_string());
    }
    Some(xml)
}

/// e-Gov's text has only the title: the main provision, not an excerpt, and every supplementary
/// one are empty (the first 7 revisions of 地方税法, all dated 2017-04-01). A text that cannot be
/// read is not empty: rendering reports it.
fn empty_text(cache: &Cache, revision_id: &str) -> bool {
    // Empty ones are under 1.3 KB; reading every file would add 20 s to a 3 s rebuild.
    if fs::metadata(cache.data_path(revision_id)).map_or(true, |m| m.len() > 16 * 1024) {
        return false;
    }
    let Some(xml) = full_text(cache, revision_id) else {
        return false;
    };
    let Ok(doc) = parse(&xml) else {
        return false;
    };
    let Ok(body) = law_body(&doc) else {
        return false;
    };
    !is_extract(body)
        && elements(body).all(|el| match tag(el) {
            "LawTitle" => true,
            "MainProvision" | "SupplProvision" => elements(el).next().is_none(),
            _ => false,
        })
}

fn body(cache: &Cache, revision_id: &str) -> Option<String> {
    let xml = full_text(cache, revision_id)?;
    let doc = parse(&xml).ok()?;
    let body = law_body(&doc).ok()?;
    Some(
        body.descendants()
            .filter_map(|n| n.text())
            .flat_map(str::chars)
            .filter(|c| !c.is_whitespace())
            .collect(),
    )
}

/// The order in which a law's revisions took effect: on one day, the later promulgated amends
/// the text as the earlier left it, and e-Gov's current revision is the last promulgated.
fn order(r: &Revision) -> (String, String, String) {
    (
        or_str(r.enforced(), or_str(r.promulgated(), "")).to_string(),
        or_str(r.promulgated(), "").to_string(),
        r.amendment_law_id().to_string(),
    )
}

/// The rows after a law's repeal that amend it: from another amending law than the repeal's,
/// with text that differs from the row before. e-Gov marks them all repealed.
fn amendments_after<'a>(
    repeal: &Revision,
    later: impl Iterator<Item = &'a Revision>,
) -> Vec<usize> {
    let Some(mut last) = repeal.body.as_deref() else {
        return vec![];
    };
    let mut out = vec![];
    for (i, r) in later.enumerate() {
        if let Some(body) = r.body.as_deref() {
            if r.amendment_law_id() != repeal.amendment_law_id() && body != last {
                out.push(i);
                last = body;
            }
        }
    }
    out
}

fn drop_redundant_repeals(mut revisions: Vec<Revision>) -> Vec<Revision> {
    revisions.sort_by_cached_key(order);
    let mut laws: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, r) in revisions.iter().enumerate() {
        laws.entry(&r.law_id).or_default().push(i);
    }
    let mut keep = vec![true; revisions.len()];
    let mut marked = vec![];
    for rows in laws.values() {
        let Some(at) = rows.iter().position(|&i| revisions[i].repealed()) else {
            continue;
        };
        let amendments = amendments_after(
            &revisions[rows[at]],
            rows[at + 1..].iter().map(|&i| &revisions[i]),
        );
        if !amendments.is_empty() {
            // e-Gov keeps amending the repealed law: its file stays, marked repealed.
            let kept: Vec<usize> = std::iter::once(rows[at])
                .chain(amendments.iter().map(|&k| rows[at + 1 + k]))
                .collect();
            for &i in &rows[at..] {
                keep[i] = kept.contains(&i);
            }
            marked.push((Repeal::of(&revisions[rows[at]]), kept));
            continue;
        }
        // A repeal is final: a later revision, even one dated the same day and ordered after it
        // (e-Gov lists that one as enforced just before the repeal), is dropped.
        let mut alive = false;
        let mut repealed = false;
        for &i in rows {
            if repealed {
                keep[i] = false;
            } else if revisions[i].repealed() {
                keep[i] = alive;
                repealed = alive;
                alive = false;
            } else {
                alive = true;
            }
        }
    }
    for (repeal, rows) in marked {
        for i in rows {
            revisions[i].repeal = Some(repeal.clone());
        }
    }
    revisions
        .into_iter()
        .zip(keep)
        .filter_map(|(r, k)| k.then_some(r))
        .collect()
}

pub fn plan(revisions: Vec<Revision>, today: &str) -> (Vec<Group>, Vec<Group>) {
    let mut groups: Vec<Group> = vec![];
    let mut index: HashMap<(Option<String>, String), usize> = HashMap::new();
    for r in drop_redundant_repeals(revisions) {
        let key = (
            r.enforced().map(str::to_string),
            r.amendment_law_id().to_string(),
        );
        let i = *index.entry(key).or_insert_with(|| {
            groups.push(Group {
                amendment_law_id: r.amendment_law_id().to_string(),
                enforced: r.enforced().map(str::to_string),
                revisions: vec![],
            });
            groups.len() - 1
        });
        groups[i].revisions.push(r);
    }
    for g in &mut groups {
        g.revisions.sort_by_cached_key(Revision::path);
    }
    groups.sort_by_cached_key(|g| {
        (
            g.commit_date(),
            or_str(g.revisions[0].promulgated(), "").to_string(),
            g.amendment_law_id.clone(),
        )
    });
    groups.into_iter().partition(|g| !g.upcoming(today))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{fixture_cache, LAW_ID};
    use serde_json::json;

    fn revision(law_id: &str, law_num: &str, law_type: &str, rev: Value) -> Revision {
        Revision {
            law_id: law_id.into(),
            law_num: law_num.into(),
            law_type: law_type.into(),
            law_info: Arc::new(json!({"law_id": law_id, "law_num": law_num})),
            rev,
            skipped: vec![],
            body: None,
            repeal: None,
        }
    }

    fn rev(
        law_id: &str,
        amend: &str,
        enforced: Option<&str>,
        promulgated: &str,
        status: &str,
        title: &str,
    ) -> Revision {
        let rid = format!(
            "{law_id}_{}_{amend}",
            enforced.unwrap_or("x").replace('-', "")
        );
        revision(
            law_id,
            &format!("{law_id}号"),
            "Act",
            json!({
                "law_revision_id": rid, "law_title": title, "amendment_law_id": amend, "amendment_law_num": format!("{amend}号"),
                "amendment_law_title": "改正法", "amendment_enforcement_date": enforced,
                "amendment_promulgate_date": promulgated, "current_revision_status": status,
            }),
        )
    }

    fn r(law_id: &str, amend: &str, enforced: &str) -> Revision {
        rev(
            law_id,
            amend,
            Some(enforced),
            "2020-01-01",
            "PreviousEnforced",
            "法",
        )
    }

    const TODAY: &str = "2099-01-01";

    fn planned(revisions: Vec<Revision>) -> (Vec<Group>, Vec<Group>) {
        plan(revisions, TODAY)
    }

    fn ids(groups: &[Group]) -> Vec<(&str, Vec<&str>)> {
        groups
            .iter()
            .map(|g| {
                (
                    g.amendment_law_id.as_str(),
                    g.revisions.iter().map(|r| r.law_id.as_str()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn kebab_cases() {
        let got: Vec<String> = ["Act", "CabinetOrder", "MinisterialOrdinance"]
            .iter()
            .map(|t| kebab(t))
            .collect();
        assert_eq!(got, ["act", "cabinet-order", "ministerial-ordinance"]);
    }

    #[test]
    fn path_shards_by_era_year_and_uses_first_law_type() {
        assert_eq!(
            revision("415AC0000000057", "", "Act", json!({})).path(),
            "laws/act/415/415AC0000000057.md"
        );
        assert_eq!(
            revision("322AC0000000067", "", "Act,CabinetOrder", json!({})).path(),
            "laws/act/322/322AC0000000067.md"
        );
    }

    #[test]
    fn one_amending_law_changing_two_laws_is_one_commit() {
        let (main, upcoming) = planned(vec![
            r("B", "Z", "2021-04-01"),
            r("A", "Z", "2021-04-01"),
            r("A", "Y", "2020-04-01"),
        ]);
        assert_eq!(ids(&main), [("Y", vec!["A"]), ("Z", vec!["A", "B"])]);
        assert!(upcoming.is_empty());
    }

    #[test]
    fn same_day_revisions_are_ordered_by_amendment_id() {
        let (main, _) = planned(vec![r("A", "Q2", "2026-07-17"), r("A", "Q1", "2026-07-17")]);
        assert_eq!(
            main.iter()
                .map(|g| g.amendment_law_id.as_str())
                .collect::<Vec<_>>(),
            ["Q1", "Q2"]
        );
    }

    #[test]
    fn same_day_revisions_are_ordered_by_promulgation_first() {
        let (main, _) = planned(vec![
            rev(
                "A",
                "Q1",
                Some("2026-01-01"),
                "2025-05-23",
                "CurrentEnforced",
                "法",
            ),
            rev(
                "A",
                "Q2",
                Some("2026-01-01"),
                "2025-01-08",
                "PreviousEnforced",
                "法",
            ),
        ]);
        assert_eq!(
            main.iter()
                .map(|g| g.amendment_law_id.as_str())
                .collect::<Vec<_>>(),
            ["Q2", "Q1"]
        );
    }

    #[test]
    fn a_due_revision_goes_on_main_whatever_its_status() {
        // e-Gov keeps every revision of some repealed laws UnEnforced (501M60000100044).
        let stuck = rev(
            "B",
            "Z",
            Some("2026-10-01"),
            "2026-09-30",
            "UnEnforced",
            "乙法",
        );
        let (main, upcoming) = plan(
            vec![
                r("A", "Y", "2026-04-01"),
                rev(
                    "A",
                    "Z",
                    Some("2026-10-01"),
                    "2026-09-30",
                    "CurrentEnforced",
                    "法",
                ),
                stuck.clone(),
                rev(
                    "A",
                    "X",
                    Some("2026-11-28"),
                    "2026-09-30",
                    "UnEnforced",
                    "法",
                ),
            ],
            "2026-11-27",
        );
        assert_eq!(ids(&main), [("Y", vec!["A"]), ("Z", vec!["A", "B"])]);
        assert_eq!(ids(&upcoming), [("X", vec!["A"])]);
        assert_eq!(plan(vec![stuck], "2026-10-01").0.len(), 1);
    }

    #[test]
    fn a_revision_e_gov_marks_as_a_repeal_is_one() {
        let mut gone = rev(
            "A",
            "Z",
            Some("2026-10-01"),
            "2026-09-30",
            "UnEnforced",
            "法",
        );
        gone.rev["repeal_status"] = json!("Repeal");
        let (main, _) = planned(vec![r("A", "Y", "2026-04-01"), gone]);
        assert!(main[1].revisions[0].repealed());
        assert!(!r("A", "Y", "2026-04-01").repealed());
    }

    #[test]
    fn unknown_enforcement_date_goes_upcoming() {
        let (main, upcoming) = planned(vec![
            r("A", "Y", "2020-04-01"),
            rev("A", "Z", None, "2026-06-01", "UnEnforced", "法"),
        ]);
        assert_eq!(
            main.iter()
                .map(|g| g.amendment_law_id.as_str())
                .collect::<Vec<_>>(),
            ["Y"]
        );
        assert_eq!(upcoming[0].commit_date(), "2026-06-01");
        assert!(upcoming[0]
            .message(&Bills::default())
            .ends_with("Amendment-Law-Id: Z\nEnforced: unknown\n"));
    }

    #[test]
    fn undetermined_enforcement_is_not_shown_as_a_date() {
        let mut r = rev(
            "A",
            "Z",
            Some("2117-12-31"),
            "2026-06-01",
            "UnEnforced",
            "法",
        );
        r.rev["amendment_enforcement_comment"] = json!("政令で定める日");
        let (_, upcoming) = planned(vec![r]);
        let m = upcoming[0].message(&Bills::default());
        assert!(m.contains("施行日: 未定（政令で定める日）\n"), "{m}");
        assert!(m.ends_with("Enforced: undetermined\n"), "{m}");
    }

    #[test]
    fn author_is_the_amending_law_number() {
        assert_eq!(
            planned(vec![r("A", "Z", "2021-04-01")]).0[0].author(),
            "Z号"
        );
        let first = revision(
            "A",
            "平成元年法律第一号",
            "Act",
            json!({"law_revision_id": "A_x", "amendment_enforcement_date": "2020-01-01"}),
        );
        assert_eq!(planned(vec![first]).0[0].author(), "平成元年法律第一号");
    }

    #[test]
    fn message_format() {
        let (main, _) = planned(vec![
            rev(
                "B",
                "Z",
                Some("2027-01-17"),
                "2026-07-17",
                "PreviousEnforced",
                "乙法",
            ),
            rev(
                "A",
                "Z",
                Some("2027-01-17"),
                "2026-07-17",
                "PreviousEnforced",
                "甲法",
            ),
        ]);
        assert_eq!(
            main[0].message(&Bills::default()),
            "改正法 施行\n\n改正法令: Z号\n公布日: 2026-07-17\n施行日: 2027-01-17\n\n変更された法令:\n- 甲法（A号）\n- 乙法（B号）\n\n\
             Amendment-Law-Id: Z\nEnforced: 2027-01-17\n"
        );
    }

    #[test]
    fn an_amending_act_names_its_bill() {
        let (main, _) = planned(vec![r("A", "508AC0000000056", "2027-01-17")]);
        assert!(main[0].message(&crate::bills::tests::sample()).ends_with(
            "Amendment-Law-Id: 508AC0000000056\nEnforced: 2027-01-17\n\
             Bill: 閣法 第221回国会 第54号\nBill-Submitter: 内閣\nBill-Url: https://example/g22109054.htm\n"
        ));
    }

    #[test]
    fn a_bill_without_a_submitter_has_no_submitter_trailer() {
        let (main, _) = planned(vec![r("A", "501AC1000000001", "2019-06-01")]);
        let m = main[0].message(&crate::bills::tests::sample());
        assert!(m.contains("Bill: 参法 第201回国会 第3号\nBill-Url: "));
        assert!(!m.contains("Bill-Submitter"));
    }

    #[test]
    fn repeal_is_kept_once_and_marked_in_message() {
        let (main, _) = planned(vec![
            r("A", "Y", "2020-04-01"),
            rev("A", "Z", Some("2021-04-01"), "2020-01-01", "Repeal", "法"),
            rev("A", "W", Some("2022-04-01"), "2020-01-01", "Repeal", "法"),
            rev(
                "B",
                "Z",
                Some("2021-04-01"),
                "2020-01-01",
                "PreviousEnforced",
                "乙法",
            ),
        ]);
        let got: Vec<_> = main
            .iter()
            .map(|g| {
                (
                    g.amendment_law_id.as_str(),
                    g.revisions
                        .iter()
                        .map(|r| (r.law_id.as_str(), r.repealed()))
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("Y", vec![("A", false)]),
                ("Z", vec![("A", true), ("B", false)])
            ]
        );
        assert!(main[1]
            .message(&Bills::default())
            .contains("- 法（A号）（廃止）\n- 乙法（B号）\n"));
    }

    #[test]
    fn a_same_day_revision_does_not_bring_a_repealed_law_back() {
        let (main, _) = planned(vec![
            r("A", "Y", "2020-04-01"),
            rev("A", "Z1", Some("2026-04-01"), "2020-01-01", "Repeal", "法"),
            r("A", "Z2", "2026-04-01"),
            r("A", "Z3", "2027-04-01"),
        ]);
        let got: Vec<_> = main
            .iter()
            .map(|g| (g.amendment_law_id.as_str(), g.revisions[0].repealed()))
            .collect();
        assert_eq!(got, [("Y", false), ("Z1", true)]);
    }

    fn repealed(law_id: &str, amend: &str, enforced: &str, body: &str) -> Revision {
        let mut r = rev(law_id, amend, Some(enforced), "2020-01-01", "Repeal", "法");
        r.rev["repeal_status"] = json!("Repeal");
        r.body = Some(body.into());
        r
    }

    fn kept(main: &[Group]) -> Vec<(&str, bool, Option<&str>)> {
        main.iter()
            .flat_map(|g| &g.revisions)
            .map(|r| {
                (
                    r.amendment_law_id(),
                    r.deletes(),
                    r.repeal.as_ref().map(|p| p.date.as_str()),
                )
            })
            .collect()
    }

    #[test]
    fn repealed_law_amended_afterwards_keeps_its_file() {
        // 420AC0000000025: repealed 2019-10-01, then amended by other laws, every row `Repeal`
        let (main, upcoming) = plan(
            vec![
                r("A", "Y", "2019-04-01"),
                repealed("A", "P", "2019-10-01", "repealed"),
                repealed("A", "Q", "2019-10-01", "same day"),
                repealed("A", "S", "2021-04-01", "later"),
                repealed("A", "S2", "2022-04-01", "later"),
                repealed("A", "P", "2023-04-01", "by the repealing law"),
                repealed("A", "T", "2027-04-01", "upcoming"),
            ],
            "2026-12-09",
        );
        let marked = Some("2019-10-01");
        assert_eq!(
            kept(&main),
            [
                ("Y", false, None),
                ("P", false, marked),
                ("Q", false, marked),
                ("S", false, marked)
            ]
        );
        assert_eq!(kept(&upcoming), [("T", false, marked)]);
        let messages: Vec<String> = main.iter().map(|g| g.message(&Bills::default())).collect();
        assert!(messages[1].contains("- 法（A号）（廃止）\n"));
        assert!(messages[2].contains("- 法（A号）\n"));
    }

    #[test]
    fn law_first_listed_as_repealed_is_created_when_amended_afterwards() {
        // 簡易生命保険法: e-Gov's first row is the repeal
        let mut expired = repealed("A", "P", "2007-10-01", "repealed");
        expired.rev["repeal_status"] = json!("Expire");
        let (main, _) = planned(vec![expired, repealed("A", "Q", "2017-06-02", "amended")]);
        assert_eq!(
            kept(&main),
            [
                ("P", false, Some("2007-10-01")),
                ("Q", false, Some("2007-10-01"))
            ]
        );
        assert_eq!(
            main[0].revisions[0].repeal.as_ref().unwrap().status,
            "Expire"
        );
    }

    #[test]
    fn plain_repeal_still_deletes_the_file() {
        let (main, _) = planned(vec![
            r("A", "Y", "2019-04-01"),
            repealed("A", "P", "2019-10-01", "repealed"),
        ]);
        assert_eq!(kept(&main), [("Y", false, None), ("P", true, None)]);
        assert!(planned(vec![repealed("A", "P", "2019-10-01", "repealed")])
            .0
            .is_empty());
    }

    #[test]
    fn duplicate_repeal_rows_are_still_dropped() {
        let mut no_text = repealed("A", "U", "2022-04-01", "");
        no_text.body = None;
        let (main, _) = planned(vec![
            r("A", "Y", "2019-04-01"),
            repealed("A", "P", "2019-10-01", "repealed"),
            repealed("A", "Q", "2020-04-01", "repealed"),
            repealed("A", "P", "2021-04-01", "changed by the repealing law"),
            no_text,
        ]);
        assert_eq!(kept(&main), [("Y", false, None), ("P", true, None)]);
    }

    #[test]
    fn repeal_of_law_never_seen_is_dropped() {
        assert!(planned(vec![rev(
            "A",
            "Z",
            Some("2021-04-01"),
            "2020-01-01",
            "Repeal",
            "法"
        )])
        .0
        .is_empty());
    }

    #[test]
    fn repealed_revision_needs_no_text() {
        let (_d, cache) = fixture_cache();
        let mut doc = cache.read(&cache.revisions_path(LAW_ID)).unwrap();
        let mut repeal = doc["revisions"][0].clone();
        repeal["law_revision_id"] = json!(format!("{LAW_ID}_20300101_999AC0000000001"));
        repeal["amendment_enforcement_date"] = json!("2030-01-01");
        repeal["current_revision_status"] = json!("Repeal");
        doc["revisions"].as_array_mut().unwrap().insert(0, repeal);
        cache.write(&cache.revisions_path(LAW_ID), &doc).unwrap();
        let l = load_revisions(&cache, None).unwrap();
        assert!(l.revisions.len() == 4 && l.excluded.is_empty() && l.skipped.is_empty());
    }

    #[test]
    fn fixture_loads_three_revisions() {
        let (_d, cache) = fixture_cache();
        let l = load_revisions(&cache, Some("Act")).unwrap();
        assert!(l.revisions.len() == 3 && l.excluded.is_empty() && l.skipped.is_empty());
        let (main, upcoming) = planned(l.revisions);
        assert_eq!(
            main.iter().map(Group::commit_date).collect::<Vec<_>>(),
            ["2016-01-01", "2019-05-01", "2020-01-01"]
        );
        assert!(upcoming.is_empty());
    }

    #[test]
    fn law_with_missing_data_is_excluded() {
        let d = tempfile::tempdir().unwrap();
        let cache = Cache::new(d.path());
        cache
            .write(
                &cache.revisions_path("A"),
                &json!({"law_info": {"law_id": "A", "law_type": "Act", "law_num": "A号"},
                        "revisions": [{"law_revision_id": "A_1_X", "law_type": "Act"}, {"law_revision_id": "A_2_Y", "law_type": "Act"}]}),
            )
            .unwrap();
        cache.write(&cache.data_path("A_1_X"), &json!({})).unwrap();
        let l = load_revisions(&cache, None).unwrap();
        assert!(l.revisions.is_empty() && l.excluded == ["A"] && l.skipped.is_empty());
    }

    #[test]
    fn revision_recorded_as_404_is_skipped_not_excluded() {
        let d = tempfile::tempdir().unwrap();
        let cache = Cache::new(d.path());
        // newest first, as e-Gov lists them
        let revs: Vec<Value> = (1..=3)
            .rev()
            .map(|n| {
                json!({"law_revision_id": format!("A_{n}_X"), "law_type": "Act",
                       "amendment_law_id": format!("Z{n}"), "amendment_enforcement_date": format!("202{n}-04-01")})
            })
            .collect();
        cache.write(&cache.revisions_path("A"), &json!({"law_info": {"law_id": "A", "law_type": "Act", "law_num": "A号"}, "revisions": revs})).unwrap();
        cache.write(&cache.data_path("A_1_X"), &json!({})).unwrap();
        cache.write(&cache.data_path("A_3_X"), &json!({})).unwrap();
        cache
            .record_failure("law_data", "A_2_X", "404 https://x/law_data/A_2_X")
            .unwrap();
        let l = load_revisions(&cache, None).unwrap();
        assert_eq!(
            l.revisions
                .iter()
                .map(Revision::revision_id)
                .collect::<Vec<_>>(),
            ["A_1_X", "A_3_X"]
        );
        assert!(l.skipped == ["A_2_X"] && l.excluded.is_empty());
        assert!(l.revisions[0].skipped.is_empty() && l.revisions[1].skipped == ["A_2_X"]);
        let (main, _) = planned(l.revisions);
        assert!(main[1]
            .message(&Bills::default())
            .ends_with("Skipped-Revision: A_2_X\n"));
    }

    #[test]
    fn revision_with_an_empty_text_is_skipped_but_an_excerpt_is_kept() {
        let d = tempfile::tempdir().unwrap();
        let cache = Cache::new(d.path());
        let xml = |body: &str| {
            let law = format!("<Law><LawBody><LawTitle>A法</LawTitle>{body}</LawBody></Law>");
            json!({"law_full_text": base64::engine::general_purpose::STANDARD.encode(law)})
        };
        let suppl = "<SupplProvision><Paragraph Num=\"1\"/></SupplProvision>";
        let texts = [
            xml("<MainProvision>\n</MainProvision><SupplProvision>\n</SupplProvision>"),
            xml(&format!("<MainProvision Extract=\"true\"/>{suppl}")),
            xml(&format!("<MainProvision/>{suppl}")),
            xml("<MainProvision><Article Num=\"1\"/></MainProvision>"),
        ];
        let revs: Vec<Value> = (1..=texts.len())
            .map(|n| {
                json!({"law_revision_id": format!("A_{n}_X"), "law_type": "Act",
                       "amendment_law_id": format!("Z{n}"), "amendment_enforcement_date": format!("202{n}-04-01")})
            })
            .collect();
        cache.write(&cache.revisions_path("A"), &json!({"law_info": {"law_id": "A", "law_type": "Act", "law_num": "A号"}, "revisions": revs})).unwrap();
        for (n, text) in texts.iter().enumerate() {
            cache
                .write(&cache.data_path(&format!("A_{}_X", n + 1)), text)
                .unwrap();
        }
        let l = load_revisions(&cache, None).unwrap();
        assert_eq!(
            l.revisions
                .iter()
                .map(Revision::revision_id)
                .collect::<Vec<_>>(),
            ["A_2_X", "A_3_X", "A_4_X"]
        );
        assert!(l.skipped == ["A_1_X"] && l.excluded.is_empty());
        assert_eq!(l.revisions[0].skipped, ["A_1_X"]);
    }
}
