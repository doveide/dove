//! What dove's closing cut off, and what `Command::Resume` takes up again:
//! plain functions over the saved branch's verdict and the run's saved
//! agents, with the words the user, the lead and a revived agent read.
//!
//! A session is interrupted when its own turn was cut off
//! ([`crate::session::interrupted_turn`]) or when agents it had started were
//! (the bus keeps them as `interrupted`). Resuming is one action on the
//! session: each agent brings back the agents it had started itself
//! ([`split`]), so the tree comes back as it was.

use dove_llm::Message;

use crate::{
    session::{Entry, EntryBody},
    subagent::bus::SavedAgent,
};

/// The entry type of [`lead_note`] in the transcript: read by the model as
/// a message that isn't the user's.
pub(crate) const RESUMED: &str = "dove_resumed";

/// What a reopened session found cut off.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Interrupted {
    /// Its own turn: an unanswered prompt, or calls whose next step never
    /// came.
    pub turn: bool,
    /// The agents that were running, oldest first.
    pub agents: Vec<String>,
}

/// What was cut off, given whether the session's own turn was (`turn`) and
/// the agents its run saved. `None`: nothing, the session is as it was left.
pub(crate) fn interrupted(turn: bool, saved: &[SavedAgent]) -> Option<Interrupted> {
    let agents: Vec<String> = saved.iter().filter(|agent| is_interrupted(agent)).map(|agent| agent.name.clone()).collect();
    (turn || !agents.is_empty()).then_some(Interrupted { turn, agents })
}

/// Whether dove's closing cut `agent` off (it was stopped or failed
/// otherwise, or finished).
pub(crate) fn is_interrupted(agent: &SavedAgent) -> bool {
    agent.status == "interrupted"
}

/// `2 agents`, `1 agent`.
fn agents_word(count: usize) -> String {
    match count {
        1 => "1 agent".to_owned(),
        count => format!("{count} agents"),
    }
}

/// `@A`, `@A and @B`, `@A, @B and @C`.
fn mentions(names: &[String]) -> String {
    let tagged: Vec<String> = names.iter().map(|name| format!("@{name}")).collect();
    match tagged.split_last() {
        None => String::new(),
        Some((only, [])) => only.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// The chat's notice of a reopened session that was cut off: what happened
/// and what Resume does. `unfinished`: the tools whose calls never finished.
pub(crate) fn notice(found: &Interrupted, unfinished: &[String]) -> String {
    let calls = match unfinished {
        [] => String::new(),
        names => format!(" ({} never finished)", names.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ")),
    };
    let working = match found.agents.len() {
        0 => String::new(),
        1 => format!("{} was working", mentions(&found.agents)),
        _ => format!("{} were working", mentions(&found.agents)),
    };
    let what = match (found.turn, found.agents.is_empty()) {
        (true, true) => format!("dove closed while this turn ran{calls}"),
        (true, false) => format!("dove closed while this turn ran{calls} and {working}"),
        (false, _) => format!("dove closed while {working}"),
    };
    let resume = match (found.turn, found.agents.len()) {
        (true, 0) => "Resume goes on from where it stopped".to_owned(),
        (true, count) => format!("Resume goes on from where it stopped, with its {}", agents_word(count)),
        (false, 1) => "Resume starts it again from where it stopped".to_owned(),
        (false, _) => "Resume starts them again from where they stopped".to_owned(),
    };
    format!("Interrupted: {what}. {resume}; or send a message to go on yourself.")
}

/// The notice where nothing can be resumed: the session's flow runs
/// without a lead, and a flow run isn't saved to go on from.
pub(crate) fn notice_unresumable(flow: &str) -> String {
    format!(
        "Interrupted: dove closed while the Flock flow ‘{flow}’ ran, so it didn't finish. Its run can't go on from where it stopped: send the prompt again to run it again."
    )
}

/// The notice where Resume brought nothing back and this agent's own turn
/// was over: the rest of the run of `flow` isn't taken up, so nothing the
/// flow runs after this agent runs a second time.
pub(crate) fn notice_rest_not_resumed(flow: &str) -> String {
    format!(
        "Nothing could go on, so the run of the Flock flow ‘{flow}’ was not resumed: what it runs after this agent doesn't \
         run again. Send the prompt again to run it again."
    )
}

/// The notice of a chat that another dove process has open: its agents may
/// be running there, so nothing here says they were cut off.
pub(crate) fn notice_elsewhere() -> String {
    "This chat is open in another dove too, and its agents may still be working there: nothing is resumed here. Close it \
     there first, then open it again."
        .to_owned()
}

/// The prompt a cut-off session was working on: the latest message of
/// `branch` the user wrote. A briefing or a reminder dove put in the
/// transcript reads as a user message too, and is none of theirs.
pub(crate) fn asked(branch: &[Entry]) -> String {
    branch
        .iter()
        .rev()
        .find_map(|entry| match &entry.body {
            EntryBody::Message { message: Message::User(user) } => {
                let text = super::split_user_content(&user.content).0;
                let own = !["<flock-briefing>", "<system-reminder"].iter().any(|mark| text.trim_start().starts_with(mark));
                own.then_some(text)
            }
            _ => None,
        })
        .unwrap_or_default()
}

/// The agents of `cut` that `parent` (`None`: the lead) had started itself,
/// each with the cut-off agents under it, which it brings back in turn;
/// and the names of those nobody brings back (their parent wasn't cut off,
/// so it is not coming back to read their result).
pub(crate) fn split(cut: Vec<SavedAgent>, parent: Option<&str>) -> (Vec<(SavedAgent, Vec<SavedAgent>)>, Vec<String>) {
    let (own, mut rest): (Vec<SavedAgent>, Vec<SavedAgent>) = cut.into_iter().partition(|agent| agent.parent.as_deref() == parent);
    let mut revived = Vec::with_capacity(own.len());
    for agent in own {
        // Everything under it, however deep.
        let mut below: Vec<SavedAgent> = Vec::new();
        let mut frontier = vec![agent.name.clone()];
        while let Some(above) = frontier.pop() {
            let (under, others): (Vec<SavedAgent>, Vec<SavedAgent>) =
                rest.into_iter().partition(|agent| agent.parent.as_deref() == Some(above.as_str()));
            rest = others;
            frontier.extend(under.iter().map(|agent| agent.name.clone()));
            below.extend(under);
        }
        revived.push((agent, below));
    }
    (revived, rest.into_iter().map(|agent| agent.name).collect())
}

/// What the lead reads, once, when its session goes on: nothing new was
/// asked, which agents are back (`revived`) and which could not be
/// (`failed`: name and why).
pub(crate) fn lead_note(turn: bool, revived: &[String], failed: &[(String, String)]) -> String {
    let mut note = String::from(
        "<system-reminder reason=\"resumed\">\ndove closed while this session was working, and has reopened. Nothing new was asked.",
    );
    if turn {
        note.push_str(
            " Go on with your turn from where it stopped. A call that was running when dove closed has a result that says \
             so: it may have done part of its work, so check before you rely on it or run it again.",
        );
    }
    if !revived.is_empty() {
        let (go, their) = if revived.len() == 1 { ("goes", "Its result reaches") } else { ("go", "Their results reach") };
        note.push_str(&format!(
            "\n{} {go} on from where dove's closing stopped {}, with the same assignment and transcript. {their} you as \
             before: don't start {} again.",
            mentions(revived),
            if revived.len() == 1 { "it" } else { "them" },
            if revived.len() == 1 { "it" } else { "them" },
        ));
    }
    for (name, why) in failed {
        note.push_str(&format!("\n@{name} was running too and could not be started again: {why}"));
    }
    note.push_str("\n</system-reminder>");
    note
}

/// What an agent reads after its saved transcript when it goes on:
/// `task` is the assignment it had, `revived` the agents it had started
/// that go on with it.
pub(crate) fn agent_prompt(task: &str, revived: &[String]) -> String {
    let mut prompt = String::from(
        "dove closed while you were working, and has reopened: you go on from where you stopped. Your work so far is above. A \
         call that was running when dove closed may have done part of its work (a file partly written, a command partly \
         run), so check what is already done before you redo anything.",
    );
    if !revived.is_empty() {
        let (go, their) = if revived.len() == 1 { ("goes", "its result reaches") } else { ("go", "their results reach") };
        prompt.push_str(&format!(
            " {} {go} on too, from where you had started {}: {their} you as before.",
            mentions(revived),
            if revived.len() == 1 { "it" } else { "them" },
        ));
    }
    prompt.push_str(&format!(" Your assignment is the one you had:\n\n{task}"));
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str, status: &str, parent: Option<&str>) -> SavedAgent {
        SavedAgent {
            name: name.into(),
            agent: "worker".into(),
            role: None,
            task: format!("{name}'s task"),
            status: status.into(),
            activity: None,
            files: Vec::new(),
            preamble: None,
            peers: None,
            parent: parent.map(str::to_owned),
            spec: None,
            node: None,
            updated_at: 0,
        }
    }

    fn names(agents: &[SavedAgent]) -> Vec<&str> {
        agents.iter().map(|agent| agent.name.as_str()).collect()
    }

    /// What Resume hands the flow as the prompt it goes on with is the
    /// user's, not the last thing dove put in the transcript for the model.
    #[test]
    fn the_prompt_a_cut_off_session_was_on_is_the_users_own() {
        use crate::session::testing::{assistant, chain, message, user};
        let branch = chain(vec![
            message(user("first")),
            message(assistant("done")),
            message(user("split the parser")),
            message(user("<flock-briefing>\nNew messages for @Flock.\n</flock-briefing>")),
            EntryBody::CustomMessage { custom_type: RESUMED.into(), content: lead_note(true, &[], &[]) },
            message(user("<system-reminder>\nYou have open plan items.\n</system-reminder>")),
        ]);
        assert_eq!(asked(&branch), "split the parser");
        assert_eq!(asked(&[]), "");
    }

    #[test]
    fn only_what_doves_closing_cut_off_counts_as_interrupted() {
        // Nothing ran: the session is as it was left.
        assert_eq!(interrupted(false, &[]), None);
        // Agents that finished, failed or were stopped on purpose stay so.
        let settled = [agent("Done", "done", None), agent("Broken", "failed", None), agent("Halted", "stopped", None)];
        assert_eq!(interrupted(false, &settled), None);
        // The lead's own turn alone.
        assert_eq!(interrupted(true, &settled), Some(Interrupted { turn: true, agents: Vec::new() }));
        // Agents alone: the lead had handed the work out and was waiting.
        let saved = [agent("Done", "done", None), agent("W1", "interrupted", None), agent("W2", "interrupted", None)];
        assert_eq!(interrupted(false, &saved), Some(Interrupted { turn: false, agents: vec!["W1".into(), "W2".into()] }));
        assert_eq!(interrupted(true, &saved).map(|found| (found.turn, found.agents.len())), Some((true, 2)));
    }

    #[test]
    fn each_agent_brings_back_the_agents_it_had_started() {
        let cut = vec![
            agent("W1", "interrupted", None),
            agent("Sub", "interrupted", Some("W1")),
            agent("W2", "interrupted", None),
            agent("Deep", "interrupted", Some("Sub")),
            // Its parent finished: nobody would read its result.
            agent("Orphan", "interrupted", Some("Finished")),
        ];
        let (revived, left) = split(cut.clone(), None);
        let shape: Vec<(&str, Vec<&str>)> = revived.iter().map(|(agent, below)| (agent.name.as_str(), names(below))).collect();
        assert_eq!(shape, [("W1", vec!["Sub", "Deep"]), ("W2", vec![])], "one resume on the parent, never one per worker");
        assert_eq!(left, ["Orphan"]);
        // W1, back, takes its own up the same way.
        let (_, below) = revived.into_iter().next().unwrap();
        let (revived, left) = split(below, Some("W1"));
        let shape: Vec<(&str, Vec<&str>)> = revived.iter().map(|(agent, below)| (agent.name.as_str(), names(below))).collect();
        assert_eq!(shape, [("Sub", vec!["Deep"])]);
        assert!(left.is_empty());
    }

    #[test]
    fn the_notice_says_what_was_cut_off_and_what_resume_does() {
        let found = |turn: bool, agents: &[&str]| Interrupted { turn, agents: agents.iter().map(|name| (*name).to_owned()).collect() };
        assert_eq!(
            notice(&found(true, &[]), &["bash".into()]),
            "Interrupted: dove closed while this turn ran (`bash` never finished). Resume goes on from where it stopped; or \
             send a message to go on yourself."
        );
        assert_eq!(
            notice(&found(true, &["W1", "W2"]), &[]),
            "Interrupted: dove closed while this turn ran and @W1 and @W2 were working. Resume goes on from where it \
             stopped, with its 2 agents; or send a message to go on yourself."
        );
        assert_eq!(
            notice(&found(false, &["W1"]), &[]),
            "Interrupted: dove closed while @W1 was working. Resume starts it again from where it stopped; or send a \
             message to go on yourself."
        );
        assert!(notice(&found(false, &["A", "B", "C"]), &[]).contains("while @A, @B and @C were working. Resume starts them again"));
    }

    #[test]
    fn the_lead_and_its_agents_are_told_what_happened() {
        let note = lead_note(true, &["W1".into(), "W2".into()], &[("W3".into(), "Unknown agent `gone`.".into())]);
        assert!(note.starts_with("<system-reminder reason=\"resumed\">") && note.ends_with("</system-reminder>"), "{note}");
        assert!(note.contains("Nothing new was asked. Go on with your turn from where it stopped."), "{note}");
        assert!(note.contains("@W1 and @W2 go on from where dove's closing stopped them"), "{note}");
        assert!(note.contains("don't start them again."), "{note}");
        assert!(note.contains("@W3 was running too and could not be started again: Unknown agent `gone`."), "{note}");
        // Agents only: the lead's turn had ended, it has nothing to go on with itself.
        let waiting = lead_note(false, &["W1".into()], &[]);
        assert!(!waiting.contains("Go on with your turn"), "{waiting}");
        assert!(
            waiting.contains("@W1 goes on from where dove's closing stopped it") && waiting.contains("Its result reaches you"),
            "{waiting}"
        );

        let prompt = agent_prompt("write the parser", &["Sub".into()]);
        assert!(prompt.starts_with("dove closed while you were working, and has reopened"), "{prompt}");
        assert!(prompt.contains("@Sub goes on too, from where you had started it"), "{prompt}");
        assert!(prompt.ends_with("Your assignment is the one you had:\n\nwrite the parser"), "{prompt}");
    }
}
