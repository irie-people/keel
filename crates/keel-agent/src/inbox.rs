//! What reaches the model while a turn runs: the user's steering and keel's
//! own news.

use crate::hooks::{PromptCheck, because, context_note};
use crate::session::AgentSession;
use keel_core::event::{EventKind, InputOrigin};
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::store::StoreError;
use keel_core::{CancellationToken, Inbox, InboxItem};
use std::collections::VecDeque;

/// What came of emptying the inbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum News {
    /// Nothing for the model.
    Nothing,
    /// The conversation has new messages.
    Added,
    /// A hook ended the turn.
    Stopped,
}

/// Items on their way from the inbox to the conversation. Those that do not
/// get there (the store failed, the user interrupted, the turn was dropped)
/// go back, ahead of what has come in since.
struct Taken {
    inbox: Inbox,
    items: VecDeque<InboxItem>,
}

impl Drop for Taken {
    fn drop(&mut self) {
        if self.items.is_empty() {
            return;
        }
        let newer = self.inbox.drain();
        for item in self.items.drain(..).chain(newer) {
            self.inbox.post(item);
        }
    }
}

impl AgentSession {
    /// Move everything in the inbox into the conversation, oldest first, each
    /// item a user message of its own. That is in order after tool results
    /// too: the results already answer their calls, and a provider that wants
    /// one user turn at a time (Anthropic) folds the messages into one. As
    /// messages of their own they are in the log with their origin, and a
    /// resumed session sends the same bytes as this one.
    ///
    /// What the user said passes the same hooks as a prompt. When `cancel`
    /// cuts them short, the rest stays in the inbox.
    ///
    /// Call it only when the last message is not waiting to be continued by
    /// the model.
    pub(crate) async fn take_inbox(
        &mut self,
        cancel: &CancellationToken,
    ) -> Result<News, StoreError> {
        let mut taken = Taken {
            inbox: self.deps.inbox.clone(),
            items: self.deps.inbox.drain().into(),
        };
        let mut news = News::Nothing;
        while let Some(item) = taken.items.front() {
            let (InboxItem::User(said) | InboxItem::Note(said)) = item;
            if said.trim().is_empty() {
                taken.items.pop_front();
                continue;
            }
            let (content, origin) = match item {
                InboxItem::User(text) => {
                    let mut content = vec![ContentBlock::text(text.clone())];
                    match self.check_prompt(text, cancel).await? {
                        PromptCheck::Fine(context) => {
                            content.extend(context.map(|c| ContentBlock::text(context_note(&c))))
                        }
                        PromptCheck::Refused(reason) => {
                            let what = "a hook refused a message you sent while keel worked";
                            self.log.warn(because(what, &reason));
                            taken.items.pop_front();
                            continue;
                        }
                        PromptCheck::Stopped => {
                            taken.items.pop_front();
                            return Ok(News::Stopped);
                        }
                        PromptCheck::Interrupted => return Ok(news),
                    }
                    (content, InputOrigin::Steer)
                }
                // Said to be keel's, so the model does not take it for the
                // user's words.
                InboxItem::Note(text) => (
                    vec![ContentBlock::text(format!("[keel] {text}"))],
                    InputOrigin::Hook,
                ),
            };
            self.record(EventKind::UserMessage {
                message: Message::new(Role::User, content),
                origin,
            })
            .await?;
            taken.items.pop_front();
            news = News::Added;
        }
        Ok(news)
    }

    /// Forget what the user said that no request has carried yet. keel's own
    /// news stays: a command that ended has still ended.
    pub(crate) fn drop_steers(&self) {
        for item in self.deps.inbox.drain() {
            if matches!(item, InboxItem::Note(_)) {
                self.deps.inbox.post(item);
            }
        }
    }
}
