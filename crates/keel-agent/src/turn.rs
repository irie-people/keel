//! The turn loop: one prompt, as many model calls and tool calls as it takes.

use crate::compact::{Compacted, Trigger};
use crate::guard::RepeatGuard;
use crate::hooks::{Failure, PromptCheck, because, context_note, error_type};
use crate::inbox::News;
use crate::session::{AgentError, AgentSession, TurnOutcome};
use keel_core::CancellationToken;
use keel_core::UserInput;
use keel_core::context::ContextBudget;
use keel_core::event::{EventKind, InputOrigin, TurnEnd};
use keel_core::hooks::HookVerdict;
use keel_core::ids::Seq;
use keel_core::message::{ContentBlock, Message, Role};
use keel_core::money::Usd;
use keel_core::provider::{ModelResponse, ProviderError, StopReason, Usage};
use keel_core::store::StoreError;
use std::time::Duration;

/// What stands between an interrupted turn and the next prompt.
const STOPPED_HERE: &str = "[keel] The turn was stopped here, before you had finished. What was \
asked above is cancelled. The next message is a new one: do only what it asks, and take the work \
above up again only if it says so.";

/// Compactions one turn may make.
const MAX_COMPACTIONS: u32 = 2;
/// Times a `pause_turn` reply is sent back before the turn gives up.
const MAX_PAUSES: u32 = 5;
/// Times a stream that broke off is tried again.
const MAX_STREAM_RETRIES: u32 = 2;
/// The longest the loop waits before trying a broken stream again.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);
/// Times a turn's stop hooks may send the model back to work.
const MAX_STOP_BLOCKS: u32 = 8;

/// What the loop sends when a reply was cut by the output limit.
const CONTINUE_PROMPT: &str = "Your last reply was cut off by the output limit. Continue exactly \
where it stopped, without repeating.";

/// The result text for the calls of a reply that ended in a way not to act on.
const NOT_ACTED_ON: &str = "not run: the reply that made this call did not end normally";

/// The running totals of one turn, and what it has done so far.
#[derive(Default)]
pub(crate) struct TurnState {
    /// The seq of the user message that started the turn.
    pub(crate) prompt: Seq,
    pub(crate) usage: Usage,
    pub(crate) cost: Option<Usd>,
    pub(crate) model_calls: u32,
    continuations: u32,
    compactions: u32,
    pauses: u32,
    /// The last reply paused, so the requests must end with it until the
    /// next reply.
    paused: bool,
    stream_retries: u32,
    stop_blocks: u32,
    /// The files were copied, or could not be; the turn does not try again.
    pub(crate) checkpointed: bool,
    pub(crate) guard: RepeatGuard,
    /// A `Stop` hook ended the turn.
    stopped_at_stop: bool,
    /// What the failure was that ended the turn.
    failure: Option<Failure>,
    text: String,
}

impl AgentSession {
    /// Run a prompt that is only text; see [`AgentSession::run_input`].
    pub async fn run_turn(
        &mut self,
        text: String,
        origin: InputOrigin,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        self.run_input(UserInput::from(text, origin), cancel).await
    }

    /// Run one prompt, with the images that came with it, to the end of its
    /// turn: persist the user's message, then call the model, run its tool
    /// calls and send their results back until it stops, the user interrupts
    /// (`cancel`), a hook ends the turn, or a limit is hit. A model or tool
    /// failure ends the turn with `TurnEnd::Error` and leaves the session
    /// usable; only the store failing is an `Err`.
    pub async fn run_input(
        &mut self,
        input: UserInput,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        self.settle().await?;
        self.flush_pending().await?;
        self.repair_dangling().await?;
        let mut t = TurnState {
            cost: self.deps.model.pricing.map(|_| Usd::ZERO),
            ..TurnState::default()
        };
        let refused = self.take_prompt(input, &mut t, &cancel).await?;
        self.log.persist(EventKind::TurnStarted).await?;
        let reason = match refused {
            Some(end) => end,
            None => self.turn_loop(&mut t, &cancel).await?,
        };
        self.log
            .persist(EventKind::TurnEnded {
                reason: reason.clone(),
                usage: t.usage,
                cost: t.cost,
                model_calls: t.model_calls,
            })
            .await?;
        self.turns += 1;
        self.cut_short |= reason == TurnEnd::Interrupted;
        self.fire_over(&reason, t.stopped_at_stop, t.failure);
        Ok(TurnOutcome {
            reason,
            text: t.text,
            usage: t.usage,
            cost: t.cost,
            model_calls: t.model_calls,
        })
    }

    /// Show the prompt to the hooks and add it to the conversation, with what
    /// the hooks have to add. When a hook refuses it, or the user interrupts
    /// the hooks, the conversation stays without it and the turn ends as this
    /// says.
    async fn take_prompt(
        &mut self,
        input: UserInput,
        t: &mut TurnState,
        cancel: &CancellationToken,
    ) -> Result<Option<TurnEnd>, StoreError> {
        if let Some(why) = self.stop_first.take() {
            self.log.warn(why);
            return Ok(Some(TurnEnd::Stopped));
        }
        let context = match self.check_prompt(&input.text, cancel).await? {
            PromptCheck::Fine(context) => context,
            PromptCheck::Refused(reason) => {
                self.log
                    .warn(because("a hook refused this prompt", &reason));
                return Ok(Some(TurnEnd::Stopped));
            }
            PromptCheck::Stopped => return Ok(Some(TurnEnd::Stopped)),
            PromptCheck::Interrupted => return Ok(Some(TurnEnd::Interrupted)),
        };
        // Without a word on it, a model that finds two prompts in a row does
        // the first one too, which the user has just stopped. The word goes
        // between them, in a message of its own: many a server hands the model
        // the two as one.
        if self.cut_short && self.messages.last().is_some_and(|m| m.role == Role::User) {
            self.record(EventKind::UserMessage {
                message: Message::user(STOPPED_HERE),
                origin: InputOrigin::Loop,
            })
            .await?;
        }
        self.cut_short = false;
        // What came too late for the last turn was said before this prompt,
        // so it goes before it: the prompt is the newest word.
        if self.take_inbox(cancel).await? == News::Stopped {
            return Ok(Some(TurnEnd::Stopped));
        }

        let mut content: Vec<ContentBlock> = input
            .images
            .into_iter()
            .map(|source| ContentBlock::Image { source })
            .collect();
        // A picture may come without words, but a message needs some content.
        if content.is_empty() || !input.text.is_empty() {
            content.push(ContentBlock::text(input.text));
        }
        let waiting = self.start_context.as_ref().filter(|c| c.sent.is_none());
        let from_hooks = waiting.map(|c| c.text.as_str()).into_iter();
        for context in from_hooks.chain(context.as_deref()) {
            content.push(ContentBlock::text(context_note(context)));
        }
        t.prompt = self
            .record(EventKind::UserMessage {
                message: Message::new(Role::User, content),
                origin: input.origin,
            })
            .await?;
        if let Some(context) = &mut self.start_context {
            context.sent.get_or_insert(t.prompt);
        }
        Ok(None)
    }

    async fn turn_loop(
        &mut self,
        t: &mut TurnState,
        cancel: &CancellationToken,
    ) -> Result<TurnEnd, AgentError> {
        loop {
            if cancel.is_cancelled() {
                return Ok(TurnEnd::Interrupted);
            }
            if t.model_calls >= self.opts.max_turns {
                return Ok(TurnEnd::MaxTurns);
            }
            self.flush_pending().await?;

            let budget = ContextBudget::new(self.used_tokens(), self.deps.model.context_window);
            if t.compactions < MAX_COMPACTIONS && budget.over(self.opts.compact_at) {
                t.compactions += 1;
                match self.compact_now(Trigger::Auto, None, cancel).await {
                    Ok(Compacted::Done) => continue,
                    // Go on with the conversation as it is.
                    Ok(Compacted::Refused) => {}
                    Ok(Compacted::Stopped) => return Ok(TurnEnd::Stopped),
                    Err(AgentError::Provider(e)) => {
                        if cancel.is_cancelled() || e == ProviderError::Cancelled {
                            return Ok(TurnEnd::Interrupted);
                        }
                        // Try the call anyway: the estimate may be pessimistic.
                        self.error(format!("compaction failed: {e}")).await?;
                        t.compactions = MAX_COMPACTIONS;
                    }
                    Err(other) => return Err(other),
                }
            }

            // A paused reply is sent back as it is; news waits one request.
            if !t.paused && self.take_inbox(cancel).await? == News::Stopped {
                return Ok(TurnEnd::Stopped);
            }
            if cancel.is_cancelled() {
                return Ok(TurnEnd::Interrupted);
            }

            let request = self.request();
            t.model_calls += 1;
            let result = match self.stream_once(request, cancel).await {
                Ok(r) if r.stop == StopReason::ContextWindowExceeded => {
                    Err(ProviderError::ContextTooLong(
                        "the reply stopped: the context window is full".to_string(),
                    ))
                }
                other => other,
            };
            let response = match result {
                Ok(response) => response,
                Err(e) => match self.after_failure(e, t, cancel).await? {
                    Some(end) => return Ok(end),
                    None => continue,
                },
            };

            let stop = response.stop.clone();
            let message = response.message.clone();
            self.take_reply(response, t).await?;

            // A reply that was refused, or broke off, is not one to act on.
            let act = !matches!(stop, StopReason::Refusal { .. } | StopReason::Other { .. });
            if message.has_tool_use() && !act {
                let answers = message
                    .tool_uses()
                    .map(|(id, _, _)| ContentBlock::tool_result(id, NOT_ACTED_ON, true))
                    .collect();
                self.record(EventKind::ToolResults {
                    message: Message::new(Role::User, answers),
                })
                .await?;
            } else if message.has_tool_use() {
                let cut_last = stop == StopReason::MaxTokens;
                let (results, end) = self.run_calls(&message, cut_last, t, cancel).await?;
                self.record(EventKind::ToolResults { message: results })
                    .await?;
                if let Some(end) = end {
                    return Ok(end);
                }
                continue;
            }

            match stop {
                StopReason::MaxTokens if t.continuations < self.opts.max_continuations => {
                    t.continuations += 1;
                    self.record(EventKind::UserMessage {
                        message: Message::user(CONTINUE_PROMPT),
                        origin: InputOrigin::Loop,
                    })
                    .await?;
                }
                StopReason::EndTurn
                | StopReason::StopSequence
                | StopReason::ToolUse
                | StopReason::MaxTokens => {
                    if let Some(end) = self.finish(&message.text(), t, cancel).await? {
                        return Ok(end);
                    }
                }
                StopReason::PauseTurn => {
                    if t.pauses >= MAX_PAUSES {
                        let text = "the model paused its turn too many times";
                        self.failed("unknown", text.to_string(), t).await?;
                        return Ok(TurnEnd::Error);
                    }
                    t.pauses += 1;
                    t.paused = true;
                }
                StopReason::Refusal { category, .. } => {
                    self.log.show(EventKind::Status {
                        text: format!(
                            "the model declined ({})",
                            category.as_deref().unwrap_or("no category given")
                        ),
                    });
                    return Ok(TurnEnd::Refusal);
                }
                StopReason::ContextWindowExceeded | StopReason::Other { .. } => {
                    let why = match &stop {
                        StopReason::Other { reason } => reason.clone(),
                        _ => "context window exceeded".to_string(),
                    };
                    let text = format!("the model stopped for an unknown reason: {why}");
                    self.failed("unknown", text, t).await?;
                    return Ok(TurnEnd::Error);
                }
            }
        }
    }

    /// Count a reply and keep it exactly as the provider returned it.
    async fn take_reply(
        &mut self,
        response: ModelResponse,
        t: &mut TurnState,
    ) -> Result<(), StoreError> {
        t.paused = false;
        t.usage.add(&response.usage);
        self.session_usage.add(&response.usage);
        if let Some(pricing) = self.deps.model.pricing {
            let cost = pricing.cost(&response.usage);
            t.cost = Some(t.cost.unwrap_or(Usd::ZERO) + cost);
            self.session_cost = Some(self.session_cost.unwrap_or(Usd::ZERO) + cost);
        }
        let used = response
            .usage
            .context_tokens()
            .saturating_add(response.usage.output_tokens);
        let text = response.message.text();
        if !text.trim().is_empty() {
            t.text = text;
        }
        self.record(EventKind::AssistantMessage { response })
            .await?;
        self.last_usage = Some((used, self.messages.len()));
        Ok(())
    }

    /// A model call failed with `e`. Compacts when the context was too long,
    /// waits when the failure may pass, and returns `None` to try again, or
    /// why the turn ends.
    async fn after_failure(
        &mut self,
        e: ProviderError,
        t: &mut TurnState,
        cancel: &CancellationToken,
    ) -> Result<Option<TurnEnd>, AgentError> {
        if cancel.is_cancelled() || e == ProviderError::Cancelled {
            return Ok(Some(TurnEnd::Interrupted));
        }
        if matches!(e, ProviderError::ContextTooLong(_)) && t.compactions < MAX_COMPACTIONS {
            t.compactions += 1;
            match self.compact_now(Trigger::Auto, None, cancel).await {
                Ok(Compacted::Done) => return Ok(None),
                Ok(Compacted::Stopped) => return Ok(Some(TurnEnd::Stopped)),
                // Without a compaction the failure stands.
                Ok(Compacted::Refused) => {}
                Err(AgentError::Provider(ce)) => {
                    if cancel.is_cancelled() || ce == ProviderError::Cancelled {
                        return Ok(Some(TurnEnd::Interrupted));
                    }
                    let text = format!("{e}; compaction failed: {ce}");
                    self.failed(error_type(&e), text, t).await?;
                    return Ok(Some(TurnEnd::Error));
                }
                Err(other) => return Err(other),
            }
        }
        if e.is_retryable() && t.stream_retries < MAX_STREAM_RETRIES {
            t.stream_retries += 1;
            self.log.show(EventKind::Status {
                text: format!("retrying after: {e}"),
            });
            let wait = e
                .retry_after()
                .unwrap_or(Duration::from_secs(1 << t.stream_retries))
                .min(MAX_RETRY_WAIT);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(Some(TurnEnd::Interrupted)),
                _ = tokio::time::sleep(wait) => {}
            }
            return Ok(None);
        }
        self.failed(error_type(&e), e.to_string(), t).await?;
        Ok(Some(TurnEnd::Error))
    }

    /// The model answered with `reply` and called no tool. The turn ends,
    /// unless something is left for the model: news in the inbox, or a stop
    /// hook that sends it back to work. `None` means go on.
    async fn finish(
        &mut self,
        reply: &str,
        t: &mut TurnState,
        cancel: &CancellationToken,
    ) -> Result<Option<TurnEnd>, StoreError> {
        match self.take_inbox(cancel).await? {
            News::Nothing => {}
            News::Added => return Ok(None),
            News::Stopped => return Ok(Some(TurnEnd::Stopped)),
        }
        let hook = self.fire_stop(reply, t.stop_blocks > 0, cancel).await?;
        if hook.stop.is_some() {
            t.stopped_at_stop = true;
            return Ok(Some(TurnEnd::Stopped));
        }
        if cancel.is_cancelled() {
            // A hook that was cut short may not have said its no.
            return Ok(Some(TurnEnd::Interrupted));
        }
        let mut why: Vec<String> = Vec::new();
        if hook.blocked || hook.verdict == Some(HookVerdict::Deny) {
            why.push(because("[keel] A hook wants more done", &hook.reason));
        }
        why.extend(hook.context.as_deref().map(context_note));
        if why.is_empty() {
            // Something may have come in while the hooks ran.
            return Ok(match self.take_inbox(cancel).await? {
                News::Nothing if cancel.is_cancelled() => Some(TurnEnd::Interrupted),
                News::Nothing => Some(TurnEnd::Completed),
                News::Added => None,
                News::Stopped => Some(TurnEnd::Stopped),
            });
        }
        if t.stop_blocks >= MAX_STOP_BLOCKS {
            self.log.warn(format!(
                "stop hooks sent the model back {MAX_STOP_BLOCKS} times, so keel ended the turn"
            ));
            return Ok(Some(TurnEnd::Completed));
        }
        t.stop_blocks += 1;
        self.record(EventKind::UserMessage {
            message: Message::user(why.join("\n")),
            origin: InputOrigin::Hook,
        })
        .await?;
        Ok(None)
    }

    /// Persist the error that ends the turn, and keep it for the hooks.
    async fn failed(
        &self,
        kind: &'static str,
        text: String,
        t: &mut TurnState,
    ) -> Result<(), StoreError> {
        t.failure = Some(Failure {
            kind,
            text: text.clone(),
        });
        self.error(text).await
    }

    /// Persist a non-fatal error.
    async fn error(&self, message: String) -> Result<(), StoreError> {
        self.log
            .persist(EventKind::Error {
                message,
                fatal: false,
            })
            .await?;
        Ok(())
    }
}
