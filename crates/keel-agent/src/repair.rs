//! Answering the tool calls a dropped turn, or a session that ended in the
//! middle of one, left without results.

use crate::session::AgentSession;
use keel_core::event::{Event, EventKind};
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::store::StoreError;

const NEVER_RAN: &str = "this call was interrupted before it ran";
const CUT_OFF: &str = "this call was cut off while it ran, so it may have done some or all of its \
work; check before you make it again";
const RESULT_LOST: &str = "this call ran to its end, but its result was lost when the turn was cut \
off; check what it did before you make it again";
const FAILURE_LOST: &str = "this call ran and failed, but its error was lost when the turn was cut \
off; check what it did before you make it again";

/// How far call `id` of the last reply came, in words for the model. A model
/// told that a call never ran would make it again, so this says what the log
/// knows.
fn what_became_of(id: &str, events: &[Event]) -> &'static str {
    let since_reply = events
        .iter()
        .rev()
        .take_while(|e| !matches!(e.kind, EventKind::AssistantMessage { .. }));
    for e in since_reply {
        match &e.kind {
            EventKind::ToolFinished {
                call_id, is_error, ..
            } if call_id == id => {
                return if *is_error { FAILURE_LOST } else { RESULT_LOST };
            }
            EventKind::ToolStarted { call_id, .. } if call_id == id => return CUT_OFF,
            _ => {}
        }
    }
    NEVER_RAN
}

impl AgentSession {
    /// Answer the calls a dropped turn left open, if it left any.
    pub(crate) async fn repair_dangling(&mut self) -> Result<(), StoreError> {
        if !self.is_dangling() {
            return Ok(());
        }
        let (_, events) = self.deps.store.load(self.session_id()).await?;
        self.answer_dangling(&events).await
    }

    /// When the conversation ends with tool calls that have no results,
    /// answer each with an error that says what `events`, the session's log,
    /// knows of it.
    pub(crate) async fn answer_dangling(&mut self, events: &[Event]) -> Result<(), StoreError> {
        if !self.is_dangling() {
            return Ok(());
        }
        let results = self
            .messages
            .last()
            .into_iter()
            .flat_map(Message::tool_uses)
            .map(|(id, _, _)| ContentBlock::tool_result(id, what_became_of(id, events), true))
            .collect();
        self.record(EventKind::ToolResults {
            message: Message::new(Role::User, results),
        })
        .await?;
        Ok(())
    }

    fn is_dangling(&self) -> bool {
        self.messages
            .last()
            .is_some_and(|last| last.role == Role::Assistant && last.has_tool_use())
    }
}
