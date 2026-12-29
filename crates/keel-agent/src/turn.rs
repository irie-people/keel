//! The turn loop: one prompt, as many model calls and tool calls as it takes.

use crate::session::{AgentError, AgentSession, TurnOutcome};
use futures::StreamExt;
use keel_core::CancellationToken;
use keel_core::UserInput;
use keel_core::context::ContextBudget;
use keel_core::event::{EventKind, InputOrigin, TurnEnd};
use keel_core::message::Message;
use keel_core::money::Usd;
use keel_core::provider::{
    CacheHints, ModelRequest, ModelResponse, ProviderError, RequestPurpose, Speed, StopReason,
    StreamEvent, Usage,
};
use std::time::Duration;

/// Compactions one turn may make.
const MAX_COMPACTIONS: u32 = 2;
/// Times a `pause_turn` reply is sent back before the turn gives up.
const MAX_PAUSES: u32 = 5;
/// Times a stream that broke off is tried again.
const MAX_STREAM_RETRIES: u32 = 2;
/// The longest the loop waits before trying a broken stream again.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);

/// What the loop sends when a reply was cut by the output limit.
const CONTINUE_PROMPT: &str = "Your last reply was cut off by the output limit. Continue exactly \
where it stopped, without repeating.";

/// The result text for a call left unanswered by a turn that was dropped.
const DROPPED_MID_CALL: &str = "this call was interrupted before it ran";

/// The running totals of one turn.
struct TurnState {
    usage: Usage,
    cost: Option<Usd>,
    model_calls: u32,
    continuations: u32,
    compactions: u32,
    pauses: u32,
    stream_retries: u32,
    text: String,
}

impl AgentSession {
    /// Run one prompt, with the images that came with it, to the end of its
    /// turn. Every front end sends its prompts through here.
    pub async fn run_input(
        &mut self,
        input: UserInput,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        self.run_turn(input.text, input.origin, cancel).await
    }

    /// Run one prompt to the end of its turn: persist the user's message,
    /// then call the model, run its tool calls and send their results back
    /// until it stops, the user interrupts (`cancel`), or a limit is hit. A
    /// model or tool failure ends the turn with `TurnEnd::Error` and leaves
    /// the session usable; only the store failing is an `Err`.
    pub async fn run_turn(
        &mut self,
        text: String,
        origin: InputOrigin,
        cancel: CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        self.flush_pending().await?;
        self.repair_dangling(DROPPED_MID_CALL).await?;
        self.record(EventKind::UserMessage {
            message: Message::user(text),
            origin,
        })
        .await?;
        self.log.persist(EventKind::TurnStarted).await?;
        let mut t = TurnState {
            usage: Usage::default(),
            cost: self.deps.model.pricing.map(|_| Usd::ZERO),
            model_calls: 0,
            continuations: 0,
            compactions: 0,
            pauses: 0,
            stream_retries: 0,
            text: String::new(),
        };
        let reason = self.turn_loop(&mut t, &cancel).await?;
        self.log
            .persist(EventKind::TurnEnded {
                reason: reason.clone(),
                usage: t.usage,
                cost: t.cost,
                model_calls: t.model_calls,
            })
            .await?;
        self.turns += 1;
        Ok(TurnOutcome {
            reason,
            text: t.text,
            usage: t.usage,
            cost: t.cost,
            model_calls: t.model_calls,
        })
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

            let budget = ContextBudget::new(self.used_tokens(), self.deps.model.context_window);
            if t.compactions < MAX_COMPACTIONS && budget.over(self.opts.compact_at) {
                t.compactions += 1;
                match self.compact_now(None, cancel.clone()).await {
                    Ok(()) => continue,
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
                Err(e) => {
                    if cancel.is_cancelled() || e == ProviderError::Cancelled {
                        return Ok(TurnEnd::Interrupted);
                    }
                    if matches!(e, ProviderError::ContextTooLong(_))
                        && t.compactions < MAX_COMPACTIONS
                    {
                        t.compactions += 1;
                        match self.compact_now(None, cancel.clone()).await {
                            Ok(()) => continue,
                            Err(AgentError::Provider(ce)) => {
                                if cancel.is_cancelled() || ce == ProviderError::Cancelled {
                                    return Ok(TurnEnd::Interrupted);
                                }
                                self.error(format!("{e}; compaction failed: {ce}")).await?;
                                return Ok(TurnEnd::Error);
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
                            _ = cancel.cancelled() => return Ok(TurnEnd::Interrupted),
                            _ = tokio::time::sleep(wait) => {}
                        }
                        continue;
                    }
                    self.error(e.to_string()).await?;
                    return Ok(TurnEnd::Error);
                }
            };

            // The reply, exactly as the provider returned it.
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
            let stop = response.stop.clone();
            let message = response.message.clone();
            let reply_text = message.text();
            if !reply_text.trim().is_empty() {
                t.text = reply_text;
            }
            self.record(EventKind::AssistantMessage { response })
                .await?;
            self.last_usage = Some((used, self.messages.len()));

            if message.has_tool_use() {
                let cut_last = stop == StopReason::MaxTokens;
                let (results, interrupted) = self.run_calls(&message, cut_last, cancel).await?;
                self.record(EventKind::ToolResults { message: results })
                    .await?;
                if interrupted {
                    return Ok(TurnEnd::Interrupted);
                }
                continue;
            }

            match stop {
                StopReason::EndTurn | StopReason::StopSequence | StopReason::ToolUse => {
                    return Ok(TurnEnd::Completed);
                }
                StopReason::MaxTokens => {
                    if t.continuations >= self.opts.max_continuations {
                        return Ok(TurnEnd::Completed);
                    }
                    t.continuations += 1;
                    self.record(EventKind::UserMessage {
                        message: Message::user(CONTINUE_PROMPT),
                        origin: InputOrigin::Loop,
                    })
                    .await?;
                }
                StopReason::PauseTurn => {
                    if t.pauses >= MAX_PAUSES {
                        self.error("the model paused its turn too many times".to_string())
                            .await?;
                        return Ok(TurnEnd::Error);
                    }
                    t.pauses += 1;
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
                    self.error(format!("the model stopped for an unknown reason: {why}"))
                        .await?;
                    return Ok(TurnEnd::Error);
                }
            }
        }
    }

    /// Persist a non-fatal error.
    async fn error(&self, message: String) -> Result<(), AgentError> {
        self.log
            .persist(EventKind::Error {
                message,
                fatal: false,
            })
            .await?;
        Ok(())
    }

    /// The request for the next model call.
    fn request(&self) -> ModelRequest {
        ModelRequest {
            model: self.deps.model.id.clone(),
            system: self.opts.system.clone(),
            messages: self.messages.clone(),
            tools: self.deps.tools.specs(),
            max_tokens: self.opts.max_tokens.min(self.deps.model.max_output_tokens),
            effort: self.opts.effort,
            thinking: self.opts.thinking,
            cache: CacheHints::default(),
            speed: Speed::Standard,
            stop_sequences: Vec::new(),
            purpose: RequestPurpose::Turn,
            session_id: Some(self.log.session_id().clone()),
        }
    }

    /// One streamed model call: deltas go to the sink, the finished reply
    /// comes back. A cancelled call ends with `ProviderError::Cancelled` and
    /// its partial reply is dropped.
    async fn stream_once(
        &self,
        request: ModelRequest,
        cancel: &CancellationToken,
    ) -> Result<ModelResponse, ProviderError> {
        let provider = self.deps.provider.clone();
        let mut stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            s = provider.stream(request, cancel.child_token()) => s?,
        };
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                ev = stream.next() => ev,
            };
            match next {
                None => {
                    return Err(ProviderError::Stream(
                        "the stream ended without a completed message".to_string(),
                    ));
                }
                Some(Err(e)) => return Err(e),
                Some(Ok(event)) => match event {
                    StreamEvent::TextDelta { text, .. } => {
                        self.log.show(EventKind::TextDelta { text });
                    }
                    StreamEvent::ThinkingDelta { text, .. } => {
                        self.log.show(EventKind::ThinkingDelta { text });
                    }
                    StreamEvent::ToolInputDelta { partial_json, .. } => {
                        self.log.show(EventKind::ToolInputDelta { partial_json });
                    }
                    StreamEvent::Completed(response) => return Ok(response),
                    StreamEvent::MessageStart { .. }
                    | StreamEvent::ToolUseStart { .. }
                    | StreamEvent::BlockStop { .. }
                    | StreamEvent::Usage(_) => {}
                },
            }
        }
    }
}
