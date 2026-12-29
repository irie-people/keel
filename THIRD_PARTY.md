# Third-party crates

Every crate keel depends on directly, as declared in the root `Cargo.toml`
(`[workspace.dependencies]`). Each is pinned with `=` to its newest release that
was at least two weeks old on 2026-12-09, the owner's rule for new
dependencies; `tools/dep_age.py` picked them from crates.io, and
`tools/lock_age.py` checks every package in `Cargo.lock`, transitive crates
included, against the same rule. Pins move only with the lead, in a change of
their own that re-checks the lock.

All licences are permissive (MIT, Apache-2.0, ISC, Unlicense or Unicode-3.0). Transitive
crates are listed in `Cargo.lock`; `cargo tree` shows how each one is reached.
The lock was last checked against the two-week rule on 2026-12-13
(docs/AUDIT-2026-12-13.md lists the 34 transitive pins made that day and the
one exception, `pin-project-lite`, kept in `tools/lock_age_allow.txt`).

| Crate | Version | Released | Licence | Source | Used for |
|---|---|---|---|---|---|
| `anyhow` | 1.0.105 | 2026-11-23 | MIT OR Apache-2.0 | https://github.com/dtolnay/anyhow | error type of the binary and the TUI |
| `async-stream` | 0.3.6 | 2024-10-01 | MIT | https://github.com/tokio-rs/async-stream | building provider event streams |
| `async-trait` | 0.1.92 | 2026-08-08 | MIT OR Apache-2.0 | https://github.com/dtolnay/async-trait | async traits usable as `dyn` (Provider, Tool...) |
| `axum` | 0.8.9 | 2026-04-14 | MIT | https://github.com/tokio-rs/axum | fake API servers in tests (dev only) |
| `base64` | 0.23.1 | 2026-08-04 | MIT OR Apache-2.0 | https://github.com/marshallpierce/rust-base64 | images in requests and tool results |
| `bytes` | 1.12.2 | 2026-11-17 | MIT | https://github.com/tokio-rs/bytes | SSE and streaming response bodies |
| `clap` | 4.6.10 | 2026-11-24 | MIT OR Apache-2.0 | https://github.com/clap-rs/clap | command-line parsing |
| `crossterm` | 0.29.0 | 2025-04-05 | MIT | https://github.com/crossterm-rs/crossterm | terminal input, raw mode, events |
| `dirs` | 7.0.0 | 2026-09-05 | MIT OR Apache-2.0 | https://codeberg.org/dirs/dirs-rs | home and configuration directories |
| `futures` | 0.3.34 | 2026-08-11 | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs | `Stream` and `StreamExt` |
| `globset` | 0.4.22 | 2026-11-22 | Unlicense OR MIT | https://github.com/BurntSushi/ripgrep/tree/master/crates/globset | glob patterns in the Glob tool and permission rules |
| `grep-matcher` | 0.1.10 | 2026-11-22 | Unlicense OR MIT | https://github.com/BurntSushi/ripgrep/tree/master/crates/matcher | the Grep tool (ripgrep's matcher trait) |
| `grep-regex` | 0.1.15 | 2026-11-22 | Unlicense OR MIT | https://github.com/BurntSushi/ripgrep/tree/master/crates/regex | the Grep tool (ripgrep's regex matcher) |
| `grep-searcher` | 0.1.18 | 2026-11-22 | Unlicense OR MIT | https://github.com/BurntSushi/ripgrep/tree/master/crates/searcher | the Grep tool (ripgrep's searcher) |
| `hex` | 0.4.3 | 2021-03-03 | MIT OR Apache-2.0 | https://github.com/KokaKiwi/rust-hex | hashes as text in checkpoints |
| `html5ever` | 0.40.1 | 2026-09-14 | MIT OR Apache-2.0 | https://github.com/servo/html5ever | the HTML tokenizer under WebFetch's own converter |
| `http` | 1.5.0 | 2026-07-29 | MIT OR Apache-2.0 | https://github.com/hyperium/http | header and status types shared with reqwest and axum |
| `icu_normalizer` | 2.4.0 | 2026-10-22 | Unicode-3.0 | https://github.com/unicode-org/icu4x | file names in their composed form, as git compares them with ignore rules on macOS |
| `ignore` | 0.4.35 | 2026-11-22 | Unlicense OR MIT | https://github.com/BurntSushi/ripgrep/tree/master/crates/ignore | directory walks that honour .gitignore, and the ignore rules a checkpoint goes by |
| `jiff` | 1.0.3 | 2026-11-24 | Unlicense OR MIT | https://github.com/BurntSushi/jiff | timestamps in events and session metadata |
| `libc` | 0.2.191 | 2026-10-16 | MIT OR Apache-2.0 | https://github.com/rust-lang/libc | process groups and signals for the Bash tool |
| `proptest` | 1.12.0 | 2026-10-10 | MIT OR Apache-2.0 | https://github.com/proptest-rs/proptest | property tests (dev only) |
| `pulldown-cmark` | 0.13.6 | 2026-10-30 | MIT | https://github.com/raphlinus/pulldown-cmark | Markdown rendering in the TUI |
| `ratatui` | 0.30.2 | 2026-06-19 | MIT | https://github.com/ratatui/ratatui | the terminal UI |
| `regex` | 1.13.2 | 2026-11-18 | MIT OR Apache-2.0 | https://github.com/rust-lang/regex | Grep modes and rule matching |
| `reqwest` | 0.13.5 | 2026-09-08 | MIT OR Apache-2.0 | https://github.com/seanmonstar/reqwest | HTTP client for providers, MCP and WebFetch |
| `rusqlite` | 0.43.0 | 2026-11-15 | MIT | https://github.com/rusqlite/rusqlite | the session index (SQLite, bundled) |
| `rustix` | 1.1.6 | 2026-10-27 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://github.com/bytecodealliance/rustix | file calls from an open folder, so a checkpoint or a rewind never follows a link |
| `rustls` | 0.23.46 | 2026-10-14 | Apache-2.0 OR ISC OR MIT | https://github.com/rustls/rustls | TLS, with aws-lc-rs and post-quantum key exchange |
| `serde` | 1.0.228 | 2025-09-27 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde | data types |
| `serde_json` | 1.0.154 | 2026-10-11 | MIT OR Apache-2.0 | https://github.com/serde-rs/json | JSON on the wire and in the session log |
| `sha2` | 0.11.1 | 2026-10-12 | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes | content hashes for checkpoints |
| `shlex` | 2.0.1 | 2026-05-17 | MIT OR Apache-2.0 | https://github.com/comex/rust-shlex | splitting commands for permission analysis |
| `similar` | 3.2.1 | 2026-10-24 | Apache-2.0 | https://github.com/mitsuhiko/similar | diffs for Edit results and the TUI |
| `strip-ansi-escapes` | 0.2.1 | 2025-01-14 | Apache-2.0/MIT | https://github.com/luser/strip-ansi-escapes | cleaning command output |
| `syntect` | 5.3.0 | 2025-09-27 | MIT | https://github.com/trishume/syntect | syntax highlighting in the TUI |
| `tempfile` | 3.27.0 | 2026-03-11 | MIT OR Apache-2.0 | https://github.com/Stebalien/tempfile | atomic file writes and test directories |
| `textwrap` | 0.16.4 | 2026-09-13 | MIT | https://github.com/mgeisler/textwrap | wrapping text in the TUI |
| `thiserror` | 2.0.21 | 2026-09-23 | MIT OR Apache-2.0 | https://github.com/dtolnay/thiserror | error enums |
| `tokio` | 1.54.1 | 2026-10-21 | MIT | https://github.com/tokio-rs/tokio | the async runtime |
| `tokio-stream` | 0.1.19 | 2026-07-22 | MIT | https://github.com/tokio-rs/tokio | stream adapters over tokio channels |
| `tokio-util` | 0.7.20 | 2026-10-09 | MIT | https://github.com/tokio-rs/tokio | cancellation tokens and codecs |
| `toml` | 1.2.3 | 2026-11-25 | MIT OR Apache-2.0 | https://github.com/toml-rs/toml | configuration files |
| `tower` | 0.5.3 | 2026-01-12 | MIT | https://github.com/tower-rs/tower | calling axum routers in tests (dev only) |
| `tracing` | 0.1.44 | 2025-12-18 | MIT | https://github.com/tokio-rs/tracing | logs |
| `tracing-subscriber` | 0.3.23 | 2026-03-13 | MIT | https://github.com/tokio-rs/tracing | log output and filtering |
| `unicode-segmentation` | 1.13.3 | 2026-06-01 | MIT OR Apache-2.0 | https://github.com/unicode-rs/unicode-segmentation | the editor's cursor |
| `unicode-width` | 0.2.3 | 2026-10-28 | MIT OR Apache-2.0 | https://github.com/unicode-rs/unicode-width | column widths in the TUI |
| `url` | 2.5.9 | 2026-11-20 | MIT OR Apache-2.0 | https://github.com/servo/rust-url | URL parsing for WebFetch and MCP |
| `uuid` | 1.29.3 | 2026-11-17 | Apache-2.0 OR MIT | https://github.com/uuid-rs/uuid | session ids (version 7) |
| `yaml-rust2` | 0.13.2 | 2026-11-21 | MIT OR Apache-2.0 | https://github.com/Ethiraric/yaml-rust2 | skill frontmatter |

Checked and not chosen (2026-12-09): `two-face`, `html2text`, `rmcp`,
`agent-client-protocol`, `nucleo-matcher`, `which`, `memchr`, `bstr`,
`indexmap`, `encoding_rs`. MCP and ACP are hand-rolled JSON-RPC over the crates
above, so a protocol change is a change in keel's own code.

## Colours

`tools/look.py` draws keel's pictures in the Evergreen palette of
[Roots](https://github.com/irie-people/roots) (`palettes/evergreen.json`,
Apache-2.0). keel itself has no fixed colours: it uses the terminal's own.
