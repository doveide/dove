//! A flow's Versions: the file as it is now, the saves on this computer
//! since its last commit, and the commits that changed it, newest first,
//! each with what changed from the one before ("Enough? uses Haiku 5
//! instead of Sonnet 5"). The caller reads git; this only puts them in order.

use crate::{
    diff::{self, Change},
    model::Flow,
    saves::Save,
};

/// One commit that changed the flow file.
#[derive(Clone, Debug, PartialEq)]
pub struct Commit {
    /// The short hash ("4f2a91c").
    pub hash: String,
    pub author: String,
    /// The author's email (compared with the user's to say "You").
    pub email: String,
    /// Unix seconds.
    pub at: i64,
    pub subject: String,
    /// The file at that commit; `None` when it was deleted or didn't read.
    pub flow: Option<Flow>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The file now, not committed yet.
    Now,
    /// A save on this computer, with its note.
    Save {
        note: Option<String>,
    },
    Commit {
        hash: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Version {
    pub source: Source,
    /// Unix seconds (`None` for Now).
    pub at: Option<i64>,
    /// "You", or the commit's author.
    pub by: String,
    /// What changed from the version before it, the version's line.
    pub title: String,
    pub changes: Vec<Change>,
    pub flow: Flow,
}

impl Version {
    /// The line under its title: "You · not committed yet", "Sam Ortiz",
    /// a save's note.
    pub fn byline(&self) -> String {
        match &self.source {
            Source::Now => format!("{} · not committed yet", self.by),
            Source::Save { note: Some(note) } => note.clone(),
            _ => self.by.clone(),
        }
    }
}

/// Who the user is in git, to tell their commits from others'.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Me {
    pub name: String,
    pub email: String,
}

impl Me {
    pub fn is(&self, name: &str, email: &str) -> bool {
        (!self.email.is_empty() && self.email.eq_ignore_ascii_case(email)) || (!self.name.is_empty() && self.name == name)
    }
}

/// The versions, newest first. `now` is the file now (`None`: deleted or
/// unreadable), `commits` newest first, `saves` newest first. A save older
/// than the newest commit is part of a commit and not listed; a version
/// equal to the one after it isn't listed twice. A save or commit of
/// another flow (one deleted that had this file name, or one in another
/// folder of the repository) isn't one of its versions.
pub fn compose(now: Option<&Flow>, commits: &[Commit], saves: &[Save], me: &Me, model_name: &dyn Fn(&str) -> String) -> Vec<Version> {
    let own = |flow: &Flow| uuid::Uuid::parse_str(flow.id.as_str()).is_ok();
    let another = |flow: &Flow| now.is_some_and(|now| own(now) && own(flow) && flow.id != now.id);
    let commits: Vec<&Commit> = commits.iter().filter(|commit| !commit.flow.as_ref().is_some_and(another)).collect();
    let newest_commit = commits.first().map(|commit| commit.at);
    let mut list: Vec<(Source, Option<i64>, String, Flow)> = Vec::new();
    if let Some(now) = now {
        list.push((Source::Now, None, "You".into(), now.clone()));
    }
    for save in saves.iter().filter(|save| !another(&save.flow)) {
        let at = i64::try_from(save.at_ms / 1000).unwrap_or(i64::MAX);
        if newest_commit.is_some_and(|commit| at <= commit) {
            continue;
        }
        list.push((Source::Save { note: save.note.clone() }, Some(at), "You".into(), save.flow.clone()));
    }
    for commit in &commits {
        let Some(flow) = &commit.flow else { continue };
        let by = if me.is(&commit.author, &commit.email) { "You".to_owned() } else { commit.author.clone() };
        list.push((Source::Commit { hash: commit.hash.clone() }, Some(commit.at), by, flow.clone()));
    }
    // Drop a version equal to the next older one: Now equal to the last save
    // or commit is that one (only it isn't "not committed").
    let mut kept: Vec<(Source, Option<i64>, String, Flow)> = Vec::new();
    for (ix, item) in list.iter().enumerate() {
        let older = list.get(ix + 1);
        if older.is_some_and(|older| diff::same(&older.3, &item.3)) {
            continue;
        }
        kept.push(item.clone());
    }
    let mut out: Vec<Version> = Vec::with_capacity(kept.len());
    for (ix, (source, at, by, flow)) in kept.iter().enumerate() {
        let (title, changes) = match kept.get(ix + 1) {
            Some(older) => {
                let changes = diff::diff(&older.3, flow, model_name).changes;
                (diff::summary(&changes), changes)
            }
            None => match source {
                Source::Commit { hash } => {
                    let subject = commits.iter().find(|commit| &commit.hash == hash).map(|commit| commit.subject.trim().to_owned());
                    (
                        if commits.last().is_some_and(|last| &last.hash == hash) {
                            "First version".to_owned()
                        } else {
                            subject.unwrap_or_default()
                        },
                        Vec::new(),
                    )
                }
                _ => ("First version".to_owned(), Vec::new()),
            },
        };
        out.push(Version { source: source.clone(), at: *at, by: by.clone(), title, changes, flow: flow.clone() });
    }
    out
}

/// What a version is compared with first, `a` being shown: the last commit
/// (what changed since it), else the version after `a`.
pub fn compared_with(versions: &[Version], a: usize) -> Option<usize> {
    let commit = versions.iter().position(|version| matches!(version.source, Source::Commit { .. })).filter(|&ix| ix > a);
    commit.or_else(|| (a + 1 < versions.len()).then_some(a + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentNode, NodeKind};

    fn base() -> Flow {
        crate::templates::template("blank").unwrap()
    }

    fn with_model(model: &str) -> Flow {
        let mut flow = base();
        for node in &mut flow.graph.nodes {
            if let NodeKind::TeamLead(agent) = &mut node.kind {
                *agent = AgentNode { model: model.into(), ..agent.clone() };
            }
        }
        flow
    }

    fn commit(hash: &str, at: i64, author: &str, flow: Flow) -> Commit {
        Commit {
            hash: hash.into(),
            author: author.into(),
            email: format!("{}@x", author.to_lowercase()),
            at,
            subject: format!("subject {hash}"),
            flow: Some(flow),
        }
    }

    /// Now, the saves since the last commit, then the commits; each says
    /// what changed from the one before, the oldest is the first version,
    /// and a teammate's commit is theirs.
    #[test]
    fn versions_read_newest_first_with_what_changed() {
        let me = Me { name: "Me".into(), email: "me@x".into() };
        let commits = [commit("b2", 2_000, "Sam", with_model("anthropic/claude-sonnet-5")), commit("a1", 1_000, "Me", base())];
        let saves = [
            Save { at_ms: 3_000_000, note: Some("Built with AI, kept by you".into()), flow: with_model("anthropic/claude-haiku-5") },
            // Before the last commit: part of it.
            Save { at_ms: 1_500_000, note: None, flow: with_model("x/old") },
        ];
        let now = with_model("anthropic/claude-opus-5-5");
        let versions = compose(Some(&now), &commits, &saves, &me, &diff::model_label);
        let lines: Vec<(String, String)> = versions.iter().map(|version| (version.title.clone(), version.byline())).collect();
        assert_eq!(
            lines,
            [
                ("Orchestrator uses Opus 5.5 instead of Haiku 5".to_owned(), "You · not committed yet".to_owned()),
                ("Orchestrator uses Haiku 5 instead of Sonnet 5".to_owned(), "Built with AI, kept by you".to_owned()),
                ("Orchestrator uses Sonnet 5 instead of Lead's model".to_owned(), "Sam".to_owned()),
                ("First version".to_owned(), "You".to_owned()),
            ]
        );
        assert_eq!(versions[2].changes[0].detail, "was Lead's model");
        // Now is first compared with the last commit, past the save; the save with the one after it.
        assert_eq!(compared_with(&versions, 0), Some(2));
        assert_eq!(compared_with(&versions, 1), Some(2));
        assert_eq!(compared_with(&versions, 2), Some(3));
        assert_eq!(compared_with(&versions, 3), None);
    }

    /// The file as committed isn't listed twice: Now is the commit.
    #[test]
    fn now_equal_to_the_last_commit_is_that_commit() {
        let commits = [commit("a1", 1_000, "Me", base())];
        let versions = compose(Some(&base()), &commits, &[], &Me::default(), &diff::model_label);
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].source, Source::Commit { hash: "a1".into() });
    }

    /// Saves and commits of another flow that had the file's name (deleted
    /// since) aren't listed.
    #[test]
    fn another_flows_saves_and_commits_are_not_its_versions() {
        let id = |n: u8| crate::model::FlowId::new(format!("00000000-0000-4000-8000-00000000000{n}"));
        let old = Flow { id: id(1), ..with_model("anthropic/claude-haiku-5") };
        let now = Flow { id: id(2), ..with_model("anthropic/claude-opus-5-5") };
        let commits = [commit("a1", 1_000, "Me", old.clone())];
        let saves =
            [Save { at_ms: 2_000_000, note: None, flow: old }, Save { at_ms: 3_000_000, note: None, flow: Flow { id: id(2), ..base() } }];
        let versions = compose(Some(&now), &commits, &saves, &Me::default(), &diff::model_label);
        assert_eq!(versions.len(), 2);
        assert!(versions.iter().all(|version| version.flow.id == id(2)));
    }
}
