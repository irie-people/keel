//! A session's way to its client.
//!
//! The sink and the approver are handed to the factory before the session
//! has an id, and a session may have things to say before the client knows
//! it. A [`Link`] holds what comes early until the client can place it.

use crate::updates::Tracker;
use crate::wire::ClientCaps;
use keel_core::CancellationToken;
use keel_core::event::Event;
use keel_core::host::EventSink;
use keel_core::ids::Seq;
use keel_core::rpc::{Peer, RpcError, Sent};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub struct Link {
    peer: Peer,
    cwd: PathBuf,
    state: Mutex<State>,
    /// The client knows the session.
    live: CancellationToken,
    /// The session is on its way out: nobody is asked about it any more.
    closing: CancellationToken,
}

struct State {
    /// Set once the session is open.
    id: Option<String>,
    /// Events kept until the client has its answer; `None` once it has.
    early: Option<Vec<Event>>,
    tracker: Tracker,
    turn: Option<Turn>,
    /// The questions put outside a turn. The protocol has the client settle
    /// those of a cancelled turn; about these it has to be told.
    questions: BTreeSet<u64>,
    /// The session is closed. What it left running may still talk, but the
    /// client is done with it.
    shut: bool,
}

/// The turn under way.
#[derive(Clone)]
pub struct Turn {
    /// The `session/prompt` request it answers.
    pub request: Value,
    pub cancel: CancellationToken,
    /// Cancelled once the client has its answer.
    pub done: CancellationToken,
}

impl Link {
    pub fn new(peer: Peer, cwd: PathBuf, caps: ClientCaps) -> Arc<Self> {
        Arc::new(Self {
            peer,
            state: Mutex::new(State {
                id: None,
                early: Some(Vec::new()),
                tracker: Tracker::new(cwd.clone(), caps),
                turn: None,
                questions: BTreeSet::new(),
                shut: false,
            }),
            cwd,
            live: CancellationToken::new(),
            closing: CancellationToken::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn id(&self) -> Option<String> {
        self.state().id.clone()
    }

    pub fn set_id(&self, id: &str) {
        self.state().id = Some(id.to_string());
    }

    /// Where the session's events go. They are sent under the lock, so the
    /// client gets them in the order they happened.
    pub fn sink(self: &Arc<Self>) -> EventSink {
        let link = self.clone();
        Arc::new(move |event: &Event| {
            let mut state = link.state();
            if state.shut {
                return;
            }
            if let Some(early) = &mut state.early {
                early.push(event.clone());
                return;
            }
            let updates = state.tracker.live(event);
            link.send_all(&state, updates);
        })
    }

    pub fn send(&self, update: Value) {
        self.send_all(&self.state(), vec![update]);
    }

    fn send_all(&self, state: &State, updates: Vec<Value>) {
        let Some(id) = &state.id else { return };
        if state.shut {
            return;
        }
        for update in updates {
            // Closed: the client left, and there is nobody to tell.
            let _ = self
                .peer
                .notify("session/update", json!({"sessionId": id, "update": update}));
        }
    }

    /// Send a loaded session's log, oldest first.
    pub fn replay(&self, events: &[&Event]) {
        let mut state = self.state();
        for event in events {
            let updates = state.tracker.replay(event);
            self.send_all(&state, updates);
        }
        let updates = state.tracker.settle();
        self.send_all(&state, updates);
        state.tracker.begin();
    }

    /// Go through a resumed session's log without a word: the client has it,
    /// and the ids it knows must not be used again.
    pub fn catch_up(&self, events: &[Event]) {
        let mut state = self.state();
        for event in events {
            state.tracker.replay(event);
        }
        state.tracker.settle();
        state.tracker.begin();
    }

    /// The client knows the session now: send what was kept, then whatever
    /// happens. Events up to `logged` are in the log a stored session came
    /// with, which the client has or did not ask for.
    pub fn go_live(&self, logged: Option<Seq>) {
        let mut state = self.state();
        for event in state.early.take().unwrap_or_default() {
            if logged.is_some_and(|last| event.seq <= last) && !event.is_ephemeral() {
                continue;
            }
            let updates = state.tracker.live(&event);
            self.send_all(&state, updates);
        }
        self.live.cancel();
    }

    /// Wait until the client knows the session; false when it closes first.
    pub async fn live(&self) -> bool {
        tokio::select! {
            biased;
            () = self.closing.cancelled() => false,
            () = self.live.cancelled() => true,
        }
    }

    /// Resolves once the session is on its way out.
    pub async fn closing(&self) {
        self.closing.cancelled().await;
    }

    /// Put a question to the user; `None` once the session is on its way out.
    pub fn question(self: &Arc<Self>, params: Value) -> Option<Question> {
        let mut state = self.state();
        if self.closing.is_cancelled() {
            return None;
        }
        let sent = self
            .peer
            .send_request("session/request_permission", params)
            .ok()?;
        let turn = state.turn.clone();
        if turn.is_none() {
            state.questions.insert(sent.id);
        }
        Some(Question {
            turn,
            _asked: Asked {
                link: self.clone(),
                id: sent.id,
            },
            sent,
        })
    }

    /// Settle every open question, and put no more.
    pub fn stop_asking(&self) {
        let mut state = self.state();
        self.closing.cancel();
        for id in std::mem::take(&mut state.questions) {
            let _ = self
                .peer
                .notify("$/cancel_request", json!({"requestId": id}));
        }
    }

    /// Say no more about this session.
    pub fn shut(&self) {
        self.stop_asking();
        let mut state = self.state();
        state.shut = true;
        state.early = None;
    }

    /// Start a turn for `request`, unless one is running.
    pub fn begin_turn(self: &Arc<Self>, request: Value) -> Option<Running> {
        let mut state = self.state();
        if state.turn.is_some() {
            return None;
        }
        let turn = Turn {
            request,
            cancel: CancellationToken::new(),
            done: CancellationToken::new(),
        };
        state.turn = Some(turn.clone());
        state.tracker.begin();
        Some(Running {
            link: self.clone(),
            turn,
        })
    }

    pub fn turn(&self) -> Option<Turn> {
        self.state().turn.clone()
    }

    pub fn is_busy(&self) -> bool {
        self.state().turn.is_some()
    }

    /// Cancel the turn under way, and give it back to wait for.
    pub fn cancel_turn(&self) -> Option<Turn> {
        let turn = self.turn()?;
        turn.cancel.cancel();
        Some(turn)
    }

    /// The id the client knows a tool call by.
    pub fn call_id(&self, id: &str) -> String {
        self.state().tracker.call_id(id)
    }

    /// The last error the turn reported.
    pub fn error(&self) -> Option<String> {
        self.state().tracker.error().map(str::to_string)
    }

    /// The model's last reply ran into its token limit.
    pub fn cut_short(&self) -> bool {
        self.state().tracker.cut_short()
    }
}

/// A question the client has yet to answer.
pub struct Question {
    /// The turn it was asked in.
    pub turn: Option<Turn>,
    _asked: Asked,
    sent: Sent,
}

impl Question {
    pub async fn answer(self) -> Result<Value, RpcError> {
        self.sent.answer().await
    }
}

/// Forgets a question that is over.
struct Asked {
    link: Arc<Link>,
    id: u64,
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.link.state().questions.remove(&self.id);
    }
}

/// Holds the session's one turn; dropping it lets the next begin.
pub struct Running {
    link: Arc<Link>,
    pub turn: Turn,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.link.state().turn = None;
    }
}
