//! The inbox: what arrives for the model while a turn is running.
//!
//! A line the user types mid-turn and the news that a background command
//! ended reach the loop the same way. The loop empties the inbox before each
//! model request, never between a tool call and its result.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

/// One thing waiting for the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboxItem {
    /// The user said it while the turn ran.
    User(String),
    /// keel's own news, such as a background command that ended.
    Note(String),
}

/// A queue shared by a session's loop and whoever has news for it. Cloning
/// gives another handle to the same queue.
#[derive(Clone, Debug, Default)]
pub struct Inbox {
    items: Arc<Mutex<VecDeque<InboxItem>>>,
}

impl Inbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an item at the back.
    pub fn post(&self, item: InboxItem) {
        self.lock().push_back(item);
    }

    /// Take everything, oldest first.
    pub fn drain(&self) -> Vec<InboxItem> {
        self.lock().drain(..).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<InboxItem>> {
        self.items.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_share_one_queue_in_order() {
        let inbox = Inbox::new();
        let other = inbox.clone();
        assert!(inbox.is_empty());
        other.post(InboxItem::User("use the other file".into()));
        inbox.post(InboxItem::Note("command 2 ended with exit 0".into()));
        assert!(!other.is_empty());
        assert_eq!(
            inbox.drain(),
            [
                InboxItem::User("use the other file".into()),
                InboxItem::Note("command 2 ended with exit 0".into()),
            ]
        );
        assert!(other.drain().is_empty());
    }
}
