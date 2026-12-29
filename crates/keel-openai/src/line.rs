//! A line in front of a server that answers only a few requests at a time.
//!
//! Many keel processes share one local server, and a server like Ollama answers
//! a handful of requests at a time: thirty agents asking at once wait past
//! their time limit and begin again, and the machine does the same work over
//! and over. [`Line`] wraps a provider and lets no more than `places` requests
//! reach the server at once; the rest wait their turn.
//!
//! A place is a lock file, `<data dir>/lines/<server>/<n>.lock`, held with
//! [`std::fs::File::try_lock`]. Every keel process on this machine that uses
//! that server takes turns in the one line, and the system frees a place when
//! its process dies, so a killed agent cannot block the others forever. A
//! place is taken before the request goes out and held until the reply ends,
//! fails, or its stream is dropped.
//!
//! A line that cannot be had never stops work. If the folder or a lock file
//! cannot be made, keel warns once and goes on without one.

use async_stream::stream;
use async_trait::async_trait;
use futures::StreamExt;
use keel_core::provider::ResponseStream;
use keel_core::{CancellationToken, ModelInfo, ModelRequest, Provider, ProviderError};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How many requests a local Ollama server answers at once when the config
/// names none. Past its own number (`OLLAMA_NUM_PARALLEL`) Ollama makes
/// requests wait, and they run into their time limit there.
pub const DEFAULT_OLLAMA_AT_ONCE: usize = 4;

/// The wait before a retry for a free place: [`MIN_WAIT`], and up to
/// [`MIN_WAIT`] plus [`SPAN_MS`] more, so that processes waiting on the same
/// line do not all try at the same moment.
const MIN_WAIT: Duration = Duration::from_millis(200);
/// The spread of waits, in milliseconds.
const SPAN_MS: u64 = 200;
/// The longest part of a server's folder name, before the hash that tells two
/// alike servers apart.
const NAME_LIMIT: usize = 80;

/// A provider that takes its turn in a line before asking the server.
///
/// See the [module](self) for what the line is for. `places` of 0 means no
/// line: every request goes straight on and no file is touched.
pub struct Line {
    inner: Arc<dyn Provider>,
    /// `<data dir>/lines/<server>`, or nothing when the folder could not be
    /// made and the line cannot be had.
    folder: Option<PathBuf>,
    places: usize,
    /// Seeds the waits, from the clock, so that two processes do not wait in
    /// lockstep.
    seed: AtomicU64,
}

impl Clone for Line {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            folder: self.folder.clone(),
            places: self.places,
            seed: AtomicU64::new(self.seed.load(Ordering::Relaxed)),
        }
    }
}

impl Line {
    /// A line of `places` in front of `inner`, for the server at `base_url`,
    /// with its lock files under `data_dir` (keel's data folder). Makes no
    /// request of its own.
    pub fn new(inner: Arc<dyn Provider>, data_dir: &Path, base_url: &str, places: usize) -> Self {
        let folder = (places > 0).then(|| {
            let folder = data_dir
                .join("lines")
                .join(safe_name(base_url.trim_end_matches('/')));
            match std::fs::create_dir_all(&folder) {
                Ok(()) => Some(folder),
                Err(error) => {
                    tracing::warn!(
                        %error,
                        server = base_url,
                        "no line in front of the server: cannot make its folder; requests go as they come"
                    );
                    None
                }
            }
        });
        Self {
            inner,
            folder: folder.flatten(),
            places,
            seed: AtomicU64::new(seeded()),
        }
    }

    /// How many requests may be at the server at once; 0 for no line.
    pub fn places(&self) -> usize {
        self.places
    }

    /// Take a place in the line, waiting while all are taken, or `None` when
    /// there is no line to take part in.
    async fn take(&self, cancel: &CancellationToken) -> Result<Option<Place>, ProviderError> {
        let Some(folder) = self.folder.clone() else {
            return Ok(None);
        };
        loop {
            if cancel.is_cancelled() {
                return Err(ProviderError::Cancelled);
            }
            for n in 0..self.places {
                match try_place(&folder, n) {
                    Ok(Some(place)) => {
                        tracing::debug!(
                            place = n,
                            places = self.places,
                            server = %folder.display(),
                            "took a place in the line"
                        );
                        return Ok(Some(place));
                    }
                    // Somebody else holds it, or it cannot be had: try the next.
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            place = n,
                            "could not take a place in the line; going on without it"
                        );
                        return Ok(None);
                    }
                }
            }
            let wait = self.pause();
            tracing::debug!(
                ms = wait.as_millis() as u64,
                "waiting for a place in the line"
            );
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// The wait before the next try: [`MIN_WAIT`], or up to [`SPAN_MS`]
    /// milliseconds more.
    fn pause(&self) -> Duration {
        let n = self.seed.fetch_add(1, Ordering::Relaxed);
        let spread = (n.wrapping_mul(6364136223846793005) >> 33) % (SPAN_MS + 1);
        MIN_WAIT + Duration::from_millis(spread)
    }
}

#[async_trait]
impl Provider for Line {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn model_info(&self, model: &str) -> Option<ModelInfo> {
        self.inner.model_info(model)
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        self.inner.list_models().await
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancel: CancellationToken,
    ) -> Result<ResponseStream, ProviderError> {
        if self.places == 0 {
            return self.inner.stream(request, cancel).await;
        }
        let mut place = self.take(&cancel).await?;
        let mut events = match self.inner.stream(request, cancel).await {
            Ok(events) => events,
            Err(error) => {
                // The request never got out: the place goes back at once.
                drop(place);
                return Err(error);
            }
        };
        Ok(Box::pin(stream! {
            while let Some(event) = events.next().await {
                yield event;
            }
            // The reply is over, so the place is free before the stream itself
            // is dropped. Dropping this stream part way through frees it too.
            drop(place.take());
        }))
    }

    async fn count_tokens(&self, request: &ModelRequest) -> Result<Option<u64>, ProviderError> {
        self.inner.count_tokens(request).await
    }
}

/// Put a line in front of `inner`, so that no more than `at_once` requests go
/// to the server at `base_url` at a time, from any keel process on this
/// machine. `at_once` of 0 means no line at all: `inner` comes back as it is
/// and no file is touched. `data_dir` is keel's data folder, where the lock
/// files live.
pub fn with_line(
    inner: Arc<dyn Provider>,
    base_url: &str,
    at_once: usize,
    data_dir: &Path,
) -> Arc<dyn Provider> {
    if at_once == 0 {
        return inner;
    }
    Arc::new(Line::new(inner, data_dir, base_url, at_once))
}

/// One place in the line: the lock file, open for as long as it is held.
///
/// Closing the file frees the place, whether the reply ended, failed or was
/// dropped, and the system frees it too when the process that held it dies.
struct Place {
    path: PathBuf,
    /// Open for as long as the place is held, and never read: closing it is
    /// what frees the place, and the lock file stays on disk for the next one
    /// to use.
    #[allow(dead_code)]
    file: File,
}

impl Drop for Place {
    fn drop(&mut self) {
        tracing::debug!(place = %self.path.display(), "the place in the line is free");
    }
}

/// Take place `n` of the line in `folder`: `Ok(None)` when it is already held,
/// `Err` when the file cannot be had at all.
fn try_place(folder: &Path, n: usize) -> std::io::Result<Option<Place>> {
    let path = folder.join(format!("{n}.lock"));
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => {}
        // Somebody else holds it: this place is not free.
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(error)) => return Err(error),
    }
    // Who holds it, so that a person looking at the line can see. Not worth
    // stopping for if it does not write. The last holder's goes first: a
    // shorter number would leave the end of a longer one.
    let _ = file.set_len(0);
    let _ = file.write_all(std::process::id().to_string().as_bytes());
    Ok(Some(Place { path, file }))
}

/// The base URL as a folder name: only letters, digits, `.` and `-` survive,
/// and a short hash of the URL tells apart two URLs that would otherwise
/// become the same name.
fn safe_name(url: &str) -> String {
    let plain: String = url
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(NAME_LIMIT)
        .collect();
    let plain = plain.trim_matches('-');
    if plain.is_empty() {
        format!("server-{:08x}", hash(url))
    } else {
        format!("{plain}-{:08x}", hash(url))
    }
}

/// A small hash of `text` (FNV-1a), only ever used in a file name.
fn hash(text: &str) -> u32 {
    let mut hash = 2166136261;
    for byte in text.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(16777619);
    }
    hash
}

/// A number to seed the waits with: the clock's nanoseconds.
fn seeded() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
