//! The signals keel answers: an interrupt stops the turn, and a hang-up or a
//! request to end closes the sessions before keel leaves.

use tokio::signal::unix::{Signal, SignalKind, signal};

/// SIGINT as it arrives. One listener for the whole loop, so that an
/// interrupt between two looks is not lost.
pub struct Interrupts(Option<Signal>);

impl Interrupts {
    /// From here on SIGINT no longer ends keel by itself.
    pub fn new() -> Self {
        let listener = signal(SignalKind::interrupt());
        if let Err(e) = &listener {
            tracing::warn!("cannot listen for interrupts: {e}");
        }
        Self(listener.ok())
    }

    /// Hears nothing: a test's own process keeps its interrupt.
    #[cfg(test)]
    pub fn none() -> Self {
        Self(None)
    }

    /// The next interrupt. Waits for ever when none can be heard.
    pub async fn next(&mut self) {
        match &mut self.0 {
            Some(listener) => {
                if listener.recv().await.is_none() {
                    self.0 = None;
                    std::future::pending::<()>().await;
                }
            }
            None => std::future::pending().await,
        }
    }
}

/// Wait to be told to end: SIGTERM or SIGHUP, and SIGINT too where no one
/// else answers it. Gives the signal's number.
pub async fn terminated(interrupt_too: bool) -> u8 {
    let (mut term, mut hup) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) {
        (Ok(term), Ok(hup)) => (term, hup),
        (Err(e), _) | (_, Err(e)) => {
            tracing::warn!("cannot listen for signals: {e}");
            return std::future::pending().await;
        }
    };
    let mut interrupts = interrupt_too.then(Interrupts::new);
    let interrupted = async {
        match &mut interrupts {
            Some(interrupts) => interrupts.next().await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = term.recv() => 15,
        _ = hup.recv() => 1,
        () = interrupted => 2,
    }
}
