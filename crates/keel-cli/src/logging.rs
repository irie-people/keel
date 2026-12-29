//! keel's log: a file, never the terminal.

use keel_core::util;

/// Write logs to `keel.log` in the data directory. The terminal is in raw
/// mode and belongs to the session, and for `keel acp` and `keel mcp`
/// standard output carries the protocol. `KEEL_LOG` sets the level.
pub fn init(verbose: bool) {
    use tracing_subscriber::EnvFilter;
    let dir = util::keel_data_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join("keel.log"))
    else {
        return;
    };
    let default = if verbose { "debug" } else { "warn" };
    let filter = EnvFilter::try_from_env("KEEL_LOG").unwrap_or_else(|_| EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(std::sync::Mutex::new(file))
        .try_init();
}
