//! Tests for the line: who waits, who gets in, and that a line which cannot
//! be had never stops work. Every test uses a temporary folder, never keel's
//! own data dir.

use super::*;
use async_trait::async_trait;
use keel_core::testing::{ScriptedProvider, stream_events};
use std::sync::atomic::{AtomicBool, AtomicUsize};

const SERVER: &str = "http://127.0.0.1:11434";

/// A temporary folder, gone when the test ends.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let unique = format!(
            "keel-line-{}-{}-{}",
            std::process::id(),
            seeded(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A provider that counts the calls that reach it, and answers each with one
/// text reply, or with a failure once [`Probe::fail`] says so. It waits for
/// nothing, so a test can see when a request got out and hold the reply's
/// stream as long as it likes.
struct Probe {
    script: ScriptedProvider,
    entered: tokio::sync::watch::Sender<usize>,
    /// Holds the channel open: a watch with no receiver refuses to send.
    _keep: tokio::sync::watch::Receiver<usize>,
    count: AtomicUsize,
    failing: AtomicBool,
}

impl Probe {
    fn new() -> Arc<Self> {
        let (entered, keep) = tokio::sync::watch::channel(0);
        Arc::new(Self {
            script: ScriptedProvider::new(),
            entered,
            _keep: keep,
            count: AtomicUsize::new(0),
            failing: AtomicBool::new(false),
        })
    }

    /// Every call from here on fails.
    fn fail(&self) {
        self.failing.store(true, Ordering::Relaxed);
    }

    /// How many calls have reached the provider.
    fn entered(&self) -> usize {
        self.count.load(Ordering::Relaxed)
    }

    /// Wait for `n` calls to have reached the provider.
    async fn await_entered(&self, n: usize) {
        let mut seen = self.entered.subscribe();
        while self.entered() < n {
            if seen.changed().await.is_err() {
                return;
            }
        }
    }

    /// How many lock files exist under `dir`, in every server's folder.
    fn locks_held(dir: &Path) -> usize {
        let Ok(lines) = std::fs::read_dir(dir.join("lines")) else {
            return 0;
        };
        let mut held = 0;
        for line in lines.flatten() {
            let Ok(files) = std::fs::read_dir(line.path()) else {
                continue;
            };
            held += files.flatten().count();
        }
        held
    }
}

#[async_trait]
impl Provider for Probe {
    fn name(&self) -> &str {
        "probe"
    }

    fn model_info(&self, _model: &str) -> Option<ModelInfo> {
        None
    }

    async fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        Ok(Vec::new())
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _cancel: CancellationToken,
    ) -> Result<ResponseStream, ProviderError> {
        let count = self.count.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.entered.send(count);
        if self.failing.load(Ordering::Relaxed) {
            return Ok(Box::pin(futures::stream::iter(vec![Err(
                ProviderError::Stream("the reply broke off".into()),
            )])));
        }
        let reply = self.script.text_response("ok");
        Ok(Box::pin(futures::stream::iter(
            stream_events(&reply).into_iter().map(Ok),
        )))
    }
}

fn request() -> ModelRequest {
    ModelRequest::simple("probe", vec![keel_core::Message::user("hi")])
}

/// A call that must not hang a test if the line never frees a place.
async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap_or_else(|_| panic!("{what} never finished"))
}

#[tokio::test(start_paused = true)]
async fn two_holders_and_a_third_waits_for_one() {
    let temp = Temp::new();
    let probe = Probe::new();
    let line = Line::new(probe.clone(), temp.path(), SERVER, 2);
    let cancel = CancellationToken::new();

    let first = within("the first call", line.stream(request(), cancel.clone())).await;
    let second = within("the second call", line.stream(request(), cancel.clone())).await;
    assert_eq!(probe.entered(), 2, "both places were free");

    let third = tokio::spawn({
        let line = line.clone();
        let cancel = cancel.clone();
        async move { line.stream(request(), cancel).await }
    });
    // Both places are taken, so the third waits.
    assert!(
        tokio::time::timeout(Duration::from_millis(50), probe.await_entered(3))
            .await
            .is_err(),
        "the third got in while both places were held"
    );
    assert_eq!(
        Probe::locks_held(temp.path()),
        2,
        "one lock file per place, and no more"
    );

    // Both replies end and their places are free, so the third gets in.
    drop(first);
    drop(second);
    within("the third call", probe.await_entered(3)).await;
    cancel.cancel();
    let _ = third.await;
}

#[tokio::test(start_paused = true)]
async fn a_dropped_stream_frees_its_place() {
    let temp = Temp::new();
    let probe = Probe::new();
    let line = Line::new(probe.clone(), temp.path(), SERVER, 1);
    let cancel = CancellationToken::new();

    let first = within("the first call", line.stream(request(), cancel.clone())).await;
    assert_eq!(probe.entered(), 1);
    drop(first);

    let second = within(
        "the call after the drop",
        line.stream(request(), cancel.clone()),
    )
    .await;
    drop(second);
    assert_eq!(probe.entered(), 2, "the place came back");
}

#[tokio::test(start_paused = true)]
async fn a_finished_reply_frees_its_place() {
    let temp = Temp::new();
    let probe = Probe::new();
    let line = Line::new(probe.clone(), temp.path(), SERVER, 1);
    let cancel = CancellationToken::new();

    let mut first = within("the first call", line.stream(request(), cancel.clone()))
        .await
        .expect("the first call");
    let mut events = 0;
    while first.next().await.is_some() {
        events += 1;
    }
    assert!(events > 0, "the reply came through");

    // The reply is over, though the stream is still alive.
    let second = within(
        "the call after the reply",
        line.stream(request(), cancel.clone()),
    )
    .await;
    drop(second);
    assert_eq!(probe.entered(), 2, "a reply that ended frees its place");
}

#[tokio::test(start_paused = true)]
async fn a_failed_reply_frees_its_place() {
    let temp = Temp::new();
    let probe = Probe::new();
    probe.fail();
    let line = Line::new(probe.clone(), temp.path(), SERVER, 1);
    let cancel = CancellationToken::new();

    let mut first = within("the first call", line.stream(request(), cancel.clone()))
        .await
        .expect("the first call");
    let error = first
        .next()
        .await
        .expect("a stream")
        .expect_err("it failed");
    assert!(matches!(error, ProviderError::Stream(_)));
    drop(first);

    let second = within(
        "the call after the failure",
        line.stream(request(), cancel.clone()),
    )
    .await;
    drop(second);
    assert_eq!(probe.entered(), 2, "a reply that failed frees its place");
}

#[tokio::test(start_paused = true)]
async fn cancelling_ends_the_wait_at_once() {
    let temp = Temp::new();
    let probe = Probe::new();
    let line = Line::new(probe.clone(), temp.path(), SERVER, 1);
    let cancel = CancellationToken::new();

    let held = within(
        "the call that takes the place",
        line.stream(request(), cancel.clone()),
    )
    .await;
    let waiting = tokio::spawn({
        let line = line.clone();
        let cancel = cancel.clone();
        async move { line.stream(request(), cancel).await }
    });
    cancel.cancel();

    let outcome = within("the cancelled wait", waiting)
        .await
        .expect("the join");
    assert!(
        matches!(outcome, Err(ProviderError::Cancelled)),
        "the wait did not end in Cancelled"
    );
    assert_eq!(probe.entered(), 1, "nothing went out");
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_cannot_be_made_never_stops_work() {
    let temp = Temp::new();
    // Where the line's folder should be, a file.
    std::fs::write(temp.path().join("lines"), b"not a folder").unwrap();
    let probe = Probe::new();
    let line = Line::new(probe.clone(), temp.path(), SERVER, 4);

    let stream = within(
        "the call with no line",
        line.stream(request(), CancellationToken::new()),
    )
    .await;
    drop(stream);
    assert_eq!(probe.entered(), 1, "the request went out anyway");
    assert!(
        !temp.path().join("lines").is_dir(),
        "the file was left as it was"
    );
}

#[tokio::test(start_paused = true)]
async fn two_lines_on_one_server_share_the_line() {
    let temp = Temp::new();
    let probe = Probe::new();
    let first_line = Line::new(probe.clone(), temp.path(), SERVER, 1);
    let second_line = Line::new(probe.clone(), temp.path(), SERVER, 1);
    let cancel = CancellationToken::new();

    let held = within(
        "the first line",
        first_line.stream(request(), cancel.clone()),
    )
    .await;
    let waiting = tokio::spawn({
        let cancel = cancel.clone();
        async move { second_line.stream(request(), cancel).await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(50), probe.await_entered(2))
            .await
            .is_err(),
        "the second line got in while the first held the place"
    );

    drop(held);
    let second = within("the second line", waiting).await.expect("the join");
    assert!(second.is_ok(), "the second line never got in");
    assert_eq!(probe.entered(), 2);

    // Another server has its own line, and its place is free at once.
    let other = Line::new(probe.clone(), temp.path(), "http://127.0.0.1:11435", 1);
    let elsewhere = within(
        "the other server",
        other.stream(request(), CancellationToken::new()),
    )
    .await;
    drop(elsewhere);
    assert_eq!(probe.entered(), 3);
    cancel.cancel();
}

#[tokio::test(start_paused = true)]
async fn no_places_means_no_line_and_no_file() {
    let temp = Temp::new();
    let probe = Probe::new();
    let inner: Arc<dyn Provider> = probe.clone();

    let same = with_line(Arc::clone(&inner), SERVER, 0, temp.path());
    assert!(
        Arc::ptr_eq(&same, &inner),
        "the provider came back as it is"
    );
    let stream = within("the call", same.stream(request(), CancellationToken::new())).await;
    drop(stream);
    assert_eq!(probe.entered(), 1);
    assert!(!temp.path().join("lines").exists(), "not a folder was made");

    // A Line of its own with no places behaves the same.
    let line = Line::new(probe.clone(), temp.path(), SERVER, 0);
    assert_eq!(line.places(), 0);
    let stream = within("the call", line.stream(request(), CancellationToken::new())).await;
    drop(stream);
    assert_eq!(probe.entered(), 2);
    assert!(!temp.path().join("lines").exists(), "not a folder was made");
}

#[test]
fn a_server_becomes_one_safe_folder_name() {
    let name = safe_name(SERVER);
    assert!(
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-'),
        "{name}"
    );
    assert_eq!(name, safe_name(SERVER), "the same server, one name");
    assert_ne!(name, safe_name("http://127.0.0.1:11434/"), "told apart");
    assert_ne!(name, safe_name("http://127.0.0.1:11434?x=1"), "told apart");
    assert!(safe_name("").starts_with("server-"));
    assert!(safe_name("/").starts_with("server-"));
    assert!(safe_name(&"h".repeat(500)).len() < 128, "kept short");
}
