//! Hosts with what the scripted ones lack: a window, words while opening, a
//! mode change, an opening or a log that waits, and a turn that panics.

use keel_core::CancellationToken;
use keel_core::async_trait;
use keel_core::checkpoint::RewindReport;
use keel_core::event::{Event, EventKind};
use keel_core::ext::CommandInfo;
use keel_core::host::{
    EventSink, HostError, HostFactory, HostStatus, OpenRequest, SessionHost, TurnReport, UserInput,
};
use keel_core::ids::{Seq, SessionId};
use keel_core::money::Usd;
use keel_core::permission::PermissionMode;
use keel_core::store::SessionMeta;
use keel_core::testing::ScriptedHosts;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

#[derive(Default)]
pub struct Odd {
    pub inner: ScriptedHosts,
    pub window: u64,
    pub warning: Option<&'static str>,
    pub opening: Option<Arc<Notify>>,
    pub entered: Arc<Notify>,
    pub mode: Option<Arc<Notify>>,
    /// Reading the log waits for this once it is read.
    pub history: Option<Arc<Notify>>,
    /// Sessions open in `bypassPermissions`.
    pub bypass: bool,
    /// Every turn panics.
    pub panics: bool,
    pub order: Arc<Mutex<Vec<&'static str>>>,
}

pub struct OddHost {
    inner: Arc<dyn SessionHost>,
    window: u64,
    mode: Option<Arc<Notify>>,
    history: Option<Arc<Notify>>,
    entered: Arc<Notify>,
    panics: bool,
    order: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait]
impl HostFactory for Odd {
    async fn open(&self, mut request: OpenRequest) -> Result<Arc<dyn SessionHost>, HostError> {
        let sink: EventSink = request.sink.clone();
        if let Some(text) = self.warning {
            sink(&Event::new(0, EventKind::Warning { text: text.into() }));
        }
        if let Some(gate) = &self.opening {
            self.entered.notify_one();
            gate.notified().await;
        }
        if self.bypass {
            request.mode = Some(PermissionMode::BypassPermissions);
        }
        Ok(Arc::new(OddHost {
            inner: self.inner.open(request).await?,
            window: self.window,
            mode: self.mode.clone(),
            history: self.history.clone(),
            entered: self.entered.clone(),
            panics: self.panics,
            order: self.order.clone(),
        }))
    }

    async fn list(&self, cwd: Option<&Path>) -> Result<Vec<SessionMeta>, HostError> {
        self.inner.list(cwd).await
    }
}

#[async_trait]
impl SessionHost for OddHost {
    fn id(&self) -> SessionId {
        self.inner.id()
    }

    fn status(&self) -> HostStatus {
        HostStatus {
            window: self.window,
            used_tokens: 1200,
            cost: Usd::parse("0.045"),
            ..self.inner.status()
        }
    }

    fn commands(&self) -> Vec<CommandInfo> {
        self.inner.commands()
    }

    async fn prompt(
        &self,
        input: UserInput,
        cancel: CancellationToken,
    ) -> Result<TurnReport, HostError> {
        self.order.lock().unwrap().push("prompt");
        assert!(!self.panics, "on purpose");
        self.inner.prompt(input, cancel).await
    }

    fn steer(&self, text: String) {
        self.inner.steer(text);
    }

    async fn set_mode(&self, mode: PermissionMode) -> Result<(), HostError> {
        if let Some(gate) = &self.mode {
            gate.notified().await;
        }
        self.order.lock().unwrap().push("mode");
        self.inner.set_mode(mode).await
    }

    async fn compact(
        &self,
        instructions: Option<String>,
        cancel: CancellationToken,
    ) -> Result<(), HostError> {
        self.inner.compact(instructions, cancel).await
    }

    async fn rewind(&self, to: Seq, files: bool) -> Result<RewindReport, HostError> {
        self.inner.rewind(to, files).await
    }

    async fn history(&self) -> Result<Vec<Event>, HostError> {
        let events = self.inner.history().await;
        if let Some(gate) = &self.history {
            self.entered.notify_one();
            gate.notified().await;
        }
        events
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}
