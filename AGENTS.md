# Working on keel

These rules apply to every agent and every contributor. The plan is
[docs/HANDOFF.md](docs/HANDOFF.md): §4 is the crate map and who owns what.

## Rust, the owner's way

- Everything is Rust, edition 2024, `rust-version` as the root `Cargo.toml`
  says. The toolchain is Homebrew's rustup; start every shell with
  `export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"`.
- Gates for your crate, before you report:
  `cargo fmt -p <crate> -- --check`,
  `cargo clippy -p <crate> --all-targets -- -D warnings`,
  `cargo test -p <crate>`. Prefix builds with `nice -n 10`; when Gabriel says
  the owner is at the Mac, also `CARGO_BUILD_JOBS=4`. Run one module's tests
  while iterating (`cargo test -p keel-core money::`), the whole crate before
  you report.
- No `unwrap` or `expect` outside tests: clippy warns on them
  (`clippy.toml` lets tests keep them) and the gates run with `-D warnings`.
  Classify errors once, in a `thiserror` enum per layer.
- Tests never sleep or poll: `#[tokio::test(start_paused = true)]`, `Notify`,
  `oneshot`, `watch`. Fake an outside API with axum on `127.0.0.1:0`. No
  network in tests.
- Money is integer micro-dollars in `Usd`, never floats.

## Dependencies

- Every external crate is declared once, in the root `Cargo.toml` under
  `[workspace.dependencies]`, pinned with `=` to its newest release that was at
  least two weeks old when it was picked (the owner's rule). Members take them
  with `name.workspace = true`.
- Never run `cargo add` or `cargo update`, never edit the root `Cargo.toml`
  or `Cargo.lock`, never run a workspace-wide `cargo fmt`. Need a crate that is
  not declared? Say so in your report and do without meanwhile.
- The lead picks versions with `tools/dep_age.py`, checks every package of the
  lock with `tools/lock_age.py`, and lists each direct crate in
  `THIRD_PARTY.md` (name, version, date, licence, source, use).
- `pin-project-lite` is the known exception to the two-week rule: every older
  0.2.x release is yanked.

## Boundaries

- Work only inside your crate's directory (`crates/<yours>/`). Every crate
  depends on `keel-core` and external crates only; `keel-cli` alone wires
  crates together.
- Write every tool description, prompt and system message yourself, for
  keel. Never copy text from a leaked prompt or from another harness's
  prompts; ideas, not text, may be taken from public code whose licence allows
  it, and then say so in your report.
- Never use the owner's Claude subscription (Claude Code's sign-in) from keel:
  Anthropic's terms forbid it. Credentials come from `ANTHROPIC_API_KEY`, else
  `ANTHROPIC_AUTH_TOKEN`, else `ant auth print-credentials --access-token`
  after `ant auth login`. Local models need none.
- Don't commit; the lead reviews and commits per crate.
- Nothing in the repository identifies a person: no names, usernames, emails,
  home paths or hostnames in code, tests, fixtures, docs or logs. Use `alice`,
  `/home/alice` and `example.com`.

## Reporting

Say what you built, the public API, the test count, what is stubbed or left,
and any crate you needed that is not declared.
