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

It runs. Since 2026-12-21 `keel` holds a working agent loop: a prompt in the
terminal (or `-p` print mode), streaming replies, the Read, Write, Edit, Glob,
Grep, LS, Bash and TodoWrite tools behind the permission modes, instruction
files (CLAUDE.md, AGENTS.md, KEEL.md with `@` imports), an append-only session
log under `~/.local/share/keel/sessions` with `--resume` and `--continue`,
compaction, and two provider families: Anthropic's Messages API and
OpenAI-compatible servers, Ollama's native API included. Tried end to end on a
local Ollama model, alone and as an Irie `+keel` session.

Still stubs: `keel-policy` (permission rules and hooks), `keel-mcp` (MCP
clients and `keel acp`) and `keel-swarm` (subagents and worktrees). The TUI is
a line editor, not the ratatui viewport HANDOFF §4 describes, which also
lists what each crate still lacks.

## Running

```sh
keel                      # a prompt; the default model is opus with Claude
                          # credentials, else the first local Ollama model
keel -m ollama/qwen4:35b-a3b-ud-q4_K_XL "explain this repo"
keel -p "list the TODOs"  # print mode: answer on stdout, exit 0 when done
keel --continue           # resume the newest session started here
keel models               # the models keel knows, with windows and prices
keel sessions             # the sessions kept on this machine
```

Claude models need `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` or `ant auth
login` (a Console account): keel never uses a Claude subscription, since
Anthropic's terms forbid it. Local models need nothing. Logs go to
`~/.local/share/keel/keel.log` (`-v` for debug; `KEEL_LOG` sets a filter), never
to the terminal.

Under Irie, a `generic` profile runs it; keel asks the terminal for bracketed
paste while its prompt waits, which is how Irie knows it may paste a task:

```toml
[profiles.keel]
harness = "generic"
command = "keel"
args = ["--model", "ollama/qwen4:35b-a3b-ud-q4_K_XL", "--permission-mode", "acceptEdits"]
```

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
