//! A page of a session's log, small enough to put before a model.

use keel_core::event::Event;
use keel_core::util::truncate_middle;
use serde_json::{Value, json};

/// The longest string an event keeps: a file read or a command's output would
/// otherwise fill the caller's context. `wait` gives the last answer whole.
const MAX_CHARS: usize = 2048;

/// Up to `limit` events after `after`, oldest first. `last_seq` is where the
/// next call reads on from, and `more` whether there is anything there yet.
pub(super) fn page(history: &[Event], after: u64, limit: usize) -> Value {
    let mut rest = history.iter().filter(|event| event.seq > after);
    let mut events = Vec::new();
    let mut last = after;
    for event in rest.by_ref().take(limit) {
        last = event.seq;
        let mut value = json!(event);
        shorten(&mut value);
        events.push(value);
    }
    json!({"events": events, "last_seq": last, "more": rest.next().is_some()})
}

fn shorten(value: &mut Value) {
    match value {
        Value::String(text) if text.len() > MAX_CHARS => {
            *text = truncate_middle(text, MAX_CHARS);
        }
        Value::Array(items) => items.iter_mut().for_each(shorten),
        Value::Object(fields) => fields.values_mut().for_each(shorten),
        _ => {}
    }
}
