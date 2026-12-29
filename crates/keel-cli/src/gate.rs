//! A sink that waits. What a session says while it opens is held until the
//! welcome is drawn, so that its notes come under the welcome and not above.

use keel_core::EventSink;
use keel_core::event::{Event, EventKind};
use std::sync::{Arc, Mutex, PoisonError};

/// Holds a session's events until [`Gate::open`], then lets them through.
pub struct Gate {
    inner: EventSink,
    /// What waits; `None` once the gate is open.
    held: Mutex<Option<Vec<Event>>>,
}

impl Gate {
    pub fn new(inner: EventSink) -> Arc<Self> {
        Arc::new(Self {
            inner,
            held: Mutex::new(Some(Vec::new())),
        })
    }

    /// The sink to give the session.
    pub fn sink(self: &Arc<Self>) -> EventSink {
        let gate = self.clone();
        Arc::new(move |event: &Event| gate.take(event))
    }

    fn take(&self, event: &Event) {
        // The prompt loop says that the mode changed as soon as it is asked
        // to change it; the log's own word of it comes a turn later.
        if matches!(event.kind, EventKind::ModeChanged { .. }) {
            return;
        }
        // The lock is kept while the event is drawn, so that nothing gets
        // ahead of what waited.
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        match held.as_mut() {
            Some(waiting) => waiting.push(event.clone()),
            None => (self.inner)(event),
        }
    }

    /// Let through what waited, but for the notes `said` already covers.
    pub fn open(&self, said: &[&str]) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        for event in held.take().unwrap_or_default() {
            if let EventKind::Warning { text } = &event.kind
                && said.contains(&text.as_str())
            {
                continue;
            }
            (self.inner)(&event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::permission::PermissionMode;

    fn warning(text: &str) -> Event {
        Event::new(0, EventKind::Warning { text: text.into() })
    }

    #[test]
    fn what_is_said_before_the_gate_opens_waits_in_order() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let gate = Gate::new(Arc::new(move |event: &Event| {
            if let EventKind::Warning { text } = &event.kind {
                log.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(text.clone());
            }
        }));
        let sink = gate.sink();
        sink(&warning("one"));
        sink(&warning("said already"));
        sink(&warning("two"));
        assert!(
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
        );
        gate.open(&["said already"]);
        sink(&warning("three"));
        sink(&Event::new(
            0,
            EventKind::ModeChanged {
                mode: PermissionMode::Plan,
            },
        ));
        let seen = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(seen, ["one", "two", "three"]);
    }
}
