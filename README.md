# keel

A coding-agent harness: the agent loop itself, in the family of Claude Code and
Codex CLI, not a control plane. One static Rust binary, `keel`, that runs any
model (Anthropic's Messages API, OpenAI-compatible servers, Ollama), keeps an
append-only session log you can resume, fork and rewind, spends tokens
carefully (byte-stable prompt prefix, compaction that rarely blocks), runs
subagents as a swarm, and reads a project's existing Claude Code setup
(CLAUDE.md, AGENTS.md, skills, commands, agents, permission rules and hooks),
so what works today keeps working.

The plan, the crate map and the rules are in [docs/HANDOFF.md](docs/HANDOFF.md).
The rules every contributor and agent follows are in [AGENTS.md](AGENTS.md).
The audit of 2026-12-13, what it found and changed, is in
[docs/AUDIT-2026-12-13.md](docs/AUDIT-2026-12-13.md).

## Where it stands

Early. `keel-core`, the shared vocabulary (messages, providers, money, ids and
test doubles), compiles and passes its tests. The other thirteen crates have
their manifests and a line of documentation each, so the workspace builds and
`Cargo.lock` is complete; their code is the swarm's work (HANDOFF §4).

## Building

The toolchain is Homebrew's rustup (stable, edition 2024). Nothing puts it on
`PATH`, so start with:

```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
```

Then the gates, which every change passes before it lands:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo test -p keel-core` runs one crate. When the owner is at the Mac, keep
builds gentle: `CARGO_BUILD_JOBS=4 nice -n 10 cargo ...`.

## Licence

MIT OR Apache-2.0, as `Cargo.toml` declares. Licence files follow once the
holder is named.
