//! The event log of a session.

use keel_core::EventSink;
use keel_core::event::{Event, EventKind};
use keel_core::ids::{Seq, SessionId};
use keel_core::store::{SessionStore, StoreError};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Numbers persisted events, appends them to the store and passes every event
/// to the sink, in order.
pub(crate) struct Log {
    store: Arc<dyn SessionStore>,
    id: SessionId,
    sink: EventSink,
    /// The last persisted seq. Held across the append so the store, the seq
    /// and the sink agree on the order even when tools run side by side.
    seq: tokio::sync::Mutex<Seq>,
    /// A copy of `seq` that ephemeral events read without waiting.
    last: AtomicU64,
}

impl Log {
    pub(crate) fn new(
        store: Arc<dyn SessionStore>,
        id: SessionId,
        sink: EventSink,
        seq: Seq,
    ) -> Self {
        Self {
            store,
            id,
            sink,
            seq: tokio::sync::Mutex::new(seq),
            last: AtomicU64::new(seq),
        }
    }

    /// Persist one event and return its seq.
    pub(crate) async fn persist(&self, kind: EventKind) -> Result<Seq, StoreError> {
        self.persist_all(vec![kind]).await
    }

    /// Persist events that belong together: the next seqs, one write to the
    /// store, then the sink. Returns the last event's seq.
    pub(crate) async fn persist_all(&self, kinds: Vec<EventKind>) -> Result<Seq, StoreError> {
        let mut seq = self.seq.lock().await;
        let events: Vec<Event> = (*seq + 1..)
            .zip(kinds)
            .map(|(n, kind)| Event::new(n, kind))
            .collect();
        self.store.append(&self.id, &events).await?;
        for event in &events {
            *seq = event.seq;
            self.last.store(event.seq, Ordering::SeqCst);
            (self.sink)(event);
        }
        Ok(*seq)
    }

    /// Show an ephemeral event, carrying the last persisted seq.
    pub(crate) fn show(&self, kind: EventKind) {
        let event = Event::new(self.last.load(Ordering::SeqCst), kind);
        (self.sink)(&event);
    }

    /// Show the user a line that is not an error.
    pub(crate) fn warn(&self, text: impl Into<String>) {
        self.show(EventKind::Warning { text: text.into() });
    }

    pub(crate) fn session_id(&self) -> &SessionId {
        &self.id
    }
}
