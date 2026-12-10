//! Branching a tab: a new tab in the same topic with the history up to one of its answers,
//! whose agent copies its own session up to there, so both can carry on separately. Redoing
//! a message is a branch from the answer before it that replaces the tab.

use std::sync::Arc;

use protocol::{
    CommandError, CommandOutput, Session, SessionEvent, SessionEventKind, SessionId, SessionRef,
    SessionStatus, StateChange, TopicId,
};

use super::{Core, Inner, internal, invalid, not_found, now_ms};
use crate::acp::ForkPoint;

const BRANCH_SUFFIX: &str = " (branch)";

impl Core {
    pub(super) fn fork_session(
        self: &Arc<Self>,
        source_id: &SessionId,
        after_seq: Option<u64>,
    ) -> Result<CommandOutput, CommandError> {
        let mut inner = self.lock();
        let source = inner
            .state
            .session(source_id)
            .ok_or_else(|| not_found("session", source_id))?
            .clone();
        let seq = match after_seq {
            Some(seq) => seq,
            None => inner
                .store
                .last_turn_end(source_id)
                .map_err(internal)?
                .ok_or_else(|| invalid("this tab has no finished answer to branch from"))?,
        };
        let machine_id = inner.machine_id().clone();
        let history = inner
            .store
            .events_through(&machine_id, source_id, seq)
            .map_err(internal)?;
        if !history
            .last()
            .is_some_and(|event| event.seq == seq && is_answer_end(event))
        {
            return Err(invalid("that isn't the end of an answer"));
        }
        let title = source.title.as_ref().map(|title| {
            let title = title.strip_suffix(BRANCH_SUFFIX).unwrap_or(title);
            format!("{title}{BRANCH_SUFFIX}")
        });
        let (topic_id, session) = self.branch(&mut inner, &source, history, title)?;
        Ok(CommandOutput::Session { topic_id, session })
    }

    pub(super) fn redo_prompt(
        self: &Arc<Self>,
        source_id: &SessionId,
        prompt_seq: u64,
        edit: bool,
    ) -> Result<CommandOutput, CommandError> {
        let (topic_id, session, text, images) = {
            let mut inner = self.lock();
            let source = inner
                .state
                .session(source_id)
                .ok_or_else(|| not_found("session", source_id))?
                .clone();
            let machine_id = inner.machine_id().clone();
            let mut history = inner
                .store
                .events_through(&machine_id, source_id, prompt_seq)
                .map_err(internal)?;
            let (text, images) = match history.pop() {
                Some(SessionEvent {
                    seq,
                    kind: SessionEventKind::UserPrompt { text, images },
                    subagent: None,
                    ..
                }) if seq == prompt_seq => (text, images),
                _ => return Err(invalid("that isn't one of your messages")),
            };
            let previous = history.iter().rposition(is_answer_end);
            let since = previous.map_or(0, |at| at + 1);
            if history[since..].iter().any(is_prompt) {
                return Err(invalid(
                    "that message came while the agent was answering another, so there's no going back to just before it",
                ));
            }
            let (topic_id, session) = match previous {
                Some(at) => {
                    history.truncate(at + 1);
                    let title = source.title.clone();
                    self.branch(&mut inner, &source, history, title)?
                }
                None => self.fresh_copy(&mut inner, &source)?,
            };
            (topic_id, session, text, images)
        };
        self.close_session(source_id, true)?;
        if edit {
            self.set_draft(session.id.clone(), text, images)?;
        } else {
            self.send_prompt(&session.id, text, images)?;
        }
        Ok(CommandOutput::Session { topic_id, session })
    }

    /// A tab right after `source` with `history`, which ends with the answer it carries on
    /// from, and whose agent copies the source's session up to there.
    fn branch(
        self: &Arc<Self>,
        inner: &mut Inner,
        source: &Session,
        history: Vec<SessionEvent>,
        title: Option<String>,
    ) -> Result<(TopicId, Session), CommandError> {
        let topic_id = topic_of(inner, &source.id)?;
        let provider = inner
            .state
            .providers
            .iter()
            .find(|p| p.agent == source.agent)
            .ok_or_else(|| invalid(format!("{} was removed from this device", source.agent)))?;
        if !provider.can_fork {
            return Err(invalid(format!("{} can't branch sessions", provider.name)));
        }
        let agent_session_id = inner
            .store
            .agent_session_id(&source.id)
            .map_err(internal)?
            .ok_or_else(|| invalid("this tab's agent hasn't started a session to branch from"))?;
        let message_id = match history.last() {
            Some(SessionEvent {
                kind: SessionEventKind::TurnEnded { last_message, .. },
                ..
            }) => last_message.clone().ok_or_else(|| {
                invalid("the agent didn't say where that answer ends, so it can't be branched")
            })?,
            _ => return Err(invalid("that isn't the end of an answer")),
        };
        let agent_cwd = match inner.store.agent_cwd(&source.id).map_err(internal)? {
            Some(cwd) => cwd,
            None => folder_path(inner, &source.id)?,
        };

        let session = Session {
            id: SessionId(crate::new_id()),
            status: SessionStatus::Starting,
            title,
            unread: false,
            // Tabs go in the order they opened, so this puts it right after the one it came from.
            opened_at_ms: source.opened_at_ms + 1,
            ..source.clone()
        };
        let reference = SessionRef {
            machine_id: inner.machine_id().clone(),
            session_id: session.id.clone(),
        };
        let starting = SessionEventKind::StatusChanged {
            status: SessionStatus::Starting,
        };
        let events: Vec<SessionEvent> = history
            .into_iter()
            // Those were about the source's agent process, not this one's.
            .filter(|event| {
                !matches!(
                    event.kind,
                    SessionEventKind::StatusChanged { .. } | SessionEventKind::AgentReady { .. }
                )
            })
            .map(|event| (event.at_ms, event.kind, event.subagent))
            .chain([(now_ms(), starting, None)])
            .zip(1..)
            .map(|((at_ms, kind, subagent), seq)| SessionEvent {
                session: reference.clone(),
                seq,
                at_ms,
                kind,
                subagent,
            })
            .collect();
        let fork = ForkPoint {
            agent_session_id,
            message_id,
        };
        // Stored before anyone hears of the tab, so following it reads the whole history.
        inner
            .store
            .insert_branch(&topic_id, &session, &fork, &agent_cwd, &events)
            .map_err(internal)?;
        inner
            .last_seq
            .insert(session.id.clone(), events.len() as u64);
        inner.emit(StateChange::SessionAdded {
            topic_id: topic_id.clone(),
            session: session.clone(),
        });
        self.spawn_agent(inner, &session, false).map_err(internal)?;
        Ok((topic_id, session))
    }

    /// A tab right after `source` with the same agent and settings and no history, for
    /// going back to before its first message, which needs no copy of the agent's session.
    fn fresh_copy(
        self: &Arc<Self>,
        inner: &mut Inner,
        source: &Session,
    ) -> Result<(TopicId, Session), CommandError> {
        let topic_id = topic_of(inner, &source.id)?;
        let cwd = folder_path(inner, &source.id)?;
        let session = Session {
            id: SessionId(crate::new_id()),
            status: SessionStatus::Starting,
            unread: false,
            opened_at_ms: source.opened_at_ms + 1,
            ..source.clone()
        };
        self.add_session(inner, &topic_id, &session, &cwd)?;
        Ok((topic_id, session))
    }
}

/// Whether an event is a message of yours to the tab's own agent, rather than a subagent's.
fn is_prompt(event: &SessionEvent) -> bool {
    event.subagent.is_none() && matches!(event.kind, SessionEventKind::UserPrompt { .. })
}

/// Whether an event ends one of the tab's own answers, rather than a subagent's.
fn is_answer_end(event: &SessionEvent) -> bool {
    event.subagent.is_none() && matches!(event.kind, SessionEventKind::TurnEnded { .. })
}

fn topic_of(inner: &Inner, session_id: &SessionId) -> Result<TopicId, CommandError> {
    inner
        .state
        .topics()
        .find(|topic| topic.sessions.iter().any(|s| &s.id == session_id))
        .map(|topic| topic.id.clone())
        .ok_or_else(|| not_found("session", session_id))
}

fn folder_path(inner: &Inner, session_id: &SessionId) -> Result<String, CommandError> {
    Ok(inner
        .folder_of(session_id)
        .ok_or_else(|| internal(anyhow::anyhow!("the session's topic has no folder")))?
        .path
        .clone())
}
