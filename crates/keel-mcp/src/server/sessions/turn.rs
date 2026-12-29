//! One session's turns: each is a task that leaves its outcome in a `watch`.

use keel_core::CancellationToken;
use keel_core::event::InputOrigin;
use keel_core::host::{HostError, SessionHost, TurnReport, UserInput};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::{OwnedSemaphorePermit, watch};

pub(super) type Outcome = Result<TurnReport, HostError>;

#[derive(Clone)]
pub(super) struct Turn {
    pub(super) cancel: CancellationToken,
    done: watch::Receiver<Option<Outcome>>,
}

impl Turn {
    /// A turn and the end its outcome is put in.
    pub(super) fn new(root: &CancellationToken) -> (Self, watch::Sender<Option<Outcome>>) {
        let (tx, done) = watch::channel(None);
        let cancel = root.child_token();
        (Self { cancel, done }, tx)
    }

    /// False too when the task died without an outcome.
    pub(super) fn running(&self) -> bool {
        self.done.borrow().is_none() && self.done.has_changed().is_ok()
    }

    pub(super) async fn outcome(&mut self) -> Outcome {
        match self.done.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.clone(),
            Err(_) => None,
        }
        .unwrap_or_else(|| Err(HostError::Failed("it stopped without a report".to_string())))
    }
}

pub(super) struct State {
    /// The latest turn, running or over.
    pub(super) turn: Turn,
    pub(super) closed: bool,
    /// The session's place among [`MAX_SESSIONS`], given back once closed.
    pub(super) slot: Option<OwnedSemaphorePermit>,
}

pub(super) struct Session {
    pub(super) host: Arc<dyn SessionHost>,
    pub(super) state: Mutex<State>,
}

impl Session {
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn turn(&self) -> Turn {
        self.state().turn.clone()
    }

    /// Run a turn, and another for what was said too late for it to read, so
    /// that a `send` answered "steered" is always acted on.
    pub(super) async fn run(
        self: Arc<Self>,
        mut text: String,
        cancel: CancellationToken,
        done: watch::Sender<Option<Outcome>>,
    ) {
        let mut earlier = None;
        loop {
            let input = UserInput::from(text, InputOrigin::Host);
            let outcome = self.host.prompt(input, cancel.clone()).await;
            let outcome = outcome.map(|report| add(earlier.take(), report));
            // The lock `send` chooses under: it either steers before this
            // looks for what is unread, or finds the turn over.
            let _state = self.state();
            if let Ok(report) = &outcome
                && !cancel.is_cancelled()
            {
                let unread = self.host.take_steers();
                if !unread.is_empty() {
                    text = unread.join("\n\n");
                    earlier = Some(report.clone());
                    continue;
                }
            }
            done.send_replace(Some(outcome));
            return;
        }
    }

    /// Cancel what runs, wait for it to end, and close the host.
    pub(super) async fn close(&self) {
        let mut turn = {
            let mut state = self.state();
            state.closed = true;
            state.turn.clone()
        };
        turn.cancel.cancel();
        let _ = turn.outcome().await;
        self.host.close().await;
        self.state().slot = None;
    }
}

/// One report for a turn and the one that followed it: the later answer and
/// end, with what both used.
fn add(earlier: Option<TurnReport>, mut report: TurnReport) -> TurnReport {
    if let Some(earlier) = earlier {
        report.usage.add(&earlier.usage);
        // Unknown in one is unknown in the sum.
        report.cost = report.cost.zip(earlier.cost).map(|(a, b)| a + b);
        report.model_calls = report.model_calls.saturating_add(earlier.model_calls);
    }
    report
}
