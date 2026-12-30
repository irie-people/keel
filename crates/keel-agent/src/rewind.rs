//! Going back: the checkpoint before a turn's first change, and the rewind
//! that takes the conversation and the files back to before a prompt.

use crate::session::{AgentError, AgentSession};
use crate::turn::TurnState;
use keel_core::event::{self, Event, EventKind, InputOrigin, TurnEnd};
use keel_core::ids::{CheckpointId, Seq};
use keel_core::store::StoreError;
use keel_core::{CancellationToken, RewindReport};

impl AgentSession {
    /// Copy the work tree before the turn's first call that may change files.
    /// Later calls of the turn do nothing here, and none does when checkpoints
    /// are switched off. A copy that cannot be made
    /// never stops the call: the user is told once a session.
    /// An interrupt does not wait for the copy; the call is not run then.
    pub(crate) async fn checkpoint(
        &mut self,
        t: &mut TurnState,
        cancel: &CancellationToken,
    ) -> Result<(), StoreError> {
        if !self.deps.checkpoints.enabled() || std::mem::replace(&mut t.checkpointed, true) {
            return Ok(());
        }
        let label = format!("turn {}", self.turns + 1);
        let taken = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Ok(()),
            taken = self.deps.checkpoints.take(&label) => taken,
        };
        let why = match taken {
            Ok(Some(id)) => {
                self.log
                    .persist(EventKind::CheckpointTaken {
                        id,
                        before: t.prompt,
                    })
                    .await?;
                return Ok(());
            }
            Ok(None) => "no checkpoint can be taken of this folder".to_string(),
            Err(e) => e.to_string(),
        };
        if !std::mem::replace(&mut self.checkpoint_warned, true) {
            self.log.warn(format!(
                "a rewind will not bring back files changed from here on: {why}"
            ));
        }
        Ok(())
    }

    /// Go back to just before the persisted event `to`, which must be a
    /// user's prompt: the conversation is rebuilt without what came after
    /// (the log keeps it, marked by a `Rewound` event), and with `files` the
    /// work tree is put back to the checkpoint taken before the first change
    /// since that prompt. When there is none the files stay as they are, the
    /// report is empty and the user is told.
    pub async fn rewind(&mut self, to: Seq, files: bool) -> Result<RewindReport, AgentError> {
        self.flush_pending().await?;
        let (_, mut events) = self.deps.store.load(self.session_id()).await?;
        check_target(&events, to)?;

        // The files first: when they cannot be put back, nothing has changed.
        let mut report = RewindReport::default();
        let mut restored = false;
        if files {
            match first_checkpoint_since(&events, to) {
                Some(id) => {
                    report = self.deps.checkpoints.restore(&id).await?;
                    restored = true;
                    for line in report.told() {
                        self.log.warn(line);
                    }
                }
                None => self.log.warn(
                    "no checkpoint was taken since that prompt, so the files stay as they are",
                ),
            }
        }

        let kind = EventKind::Rewound {
            to_seq: to,
            files: restored,
        };
        let seq = self.log.persist(kind.clone()).await?;
        events.push(Event::new(seq, kind));
        self.rebuild(&event::in_force(&events));
        // What the user said since then is as gone as the rest.
        self.drop_steers();
        // The start hooks' context went with a message that is gone now.
        if let Some(context) = &mut self.start_context
            && context.sent.is_some_and(|sent| sent >= to)
        {
            context.sent = None;
        }
        Ok(report)
    }

    /// Make the conversation what the events in force say it is: the messages
    /// since the last compaction.
    pub(crate) fn rebuild(&mut self, in_force: &[&Event]) {
        let since = in_force
            .iter()
            .rposition(|e| matches!(e.kind, EventKind::Compacted { .. }))
            .map_or(0, |i| i + 1);
        let kept: Vec<Event> = in_force[since..].iter().map(|e| (*e).clone()).collect();
        self.messages = event::transcript(&kept);
        self.cut_short = in_force.iter().fold(false, |cut, e| match &e.kind {
            EventKind::UserMessage { .. } => false,
            EventKind::TurnEnded { reason, .. } => cut || *reason == TurnEnd::Interrupted,
            _ => cut,
        });
        self.last_usage = None;
    }
}

/// Whether event `to` is a prompt of the user's that still counts.
fn check_target(events: &[Event], to: Seq) -> Result<(), AgentError> {
    let kept = event::in_force(events);
    let refuse = |why: String| Err(AgentError::Rewind(why));
    let Some(target) = kept.iter().find(|e| e.seq == to) else {
        return refuse(format!("the conversation has no event {to}"));
    };
    let EventKind::UserMessage { origin, .. } = &target.kind else {
        return refuse(format!("event {to} is not a prompt"));
    };
    match origin {
        InputOrigin::Terminal
        | InputOrigin::Argument
        | InputOrigin::Host
        | InputOrigin::Subagent => Ok(()),
        // A checkpoint covers a whole turn, so half of one cannot be undone.
        InputOrigin::Steer => refuse(format!(
            "event {to} was said while a turn ran; go back to the prompt that started the turn"
        )),
        InputOrigin::Loop | InputOrigin::Hook => {
            refuse(format!("event {to} was written by keel, not by the user"))
        }
    }
}

/// The copy of the files as they were at prompt `to`: the first checkpoint of
/// that turn or a later one. Turns that were rewound count too, since an
/// earlier rewind may have left their files in place.
fn first_checkpoint_since(events: &[Event], to: Seq) -> Option<CheckpointId> {
    events.iter().find_map(|e| match &e.kind {
        EventKind::CheckpointTaken { id, before } if *before >= to => Some(id.clone()),
        _ => None,
    })
}
