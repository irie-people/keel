# keel

A coding-agent harness: the agent loop itself, in the family of Claude Code and
Codex CLI, not a control plane. One static Rust binary, `keel`, that runs any
model (Anthropic's Messages API, OpenAI-compatible servers, Ollama), keeps an
append-only session log you can resume, fork and rewind, spends tokens
carefully (byte-stable prompt prefix, compaction that rarely blocks), runs
subagents as a swarm, and reads a project's existing Claude Code setup
(CLAUDE.md, AGENTS.md, skills, commands, agents, permission rules and hooks),
so what works today keeps working.

keel is free for anyone to use, under MIT or Apache-2.0, and whole by itself. It
is also the engine that [Irie](https://github.com/irie-people/irie) is moving
to. How far it covers what we use in Claude Code is in
[docs/PARITY.md](docs/PARITY.md).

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

Since 2026-12-29 it holds to permission rules and runs commands in a sandbox
(below). Still stubs: `keel-mcp` (MCP clients and `keel acp`) and `keel-swarm`
(subagents and worktrees); hooks are not written yet. The TUI is a line editor,
not the ratatui viewport HANDOFF §4 describes. What comes next, and why, is in
[docs/ROADMAP.md](docs/ROADMAP.md).

## Running

```sh
keel                      # a prompt; the default model is the config's, else
                          # the local one Ollama has loaded, else opus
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

### Rules and the sandbox

keel honours permission rules in Claude Code's syntax (`Read(~/private/**)`,
`Bash(git push:*)`), from `[permissions]` in `~/.config/keel/config.toml`, from
Claude Code's user and project `settings.json`, and from `--settings FILE`. A
deny holds in every mode, for a shell command that names the path as for Read,
and searches leave closed files out. A project's machine-local Claude Code
settings are not read yet.

On macOS, commands run under Seatbelt: they write to the working directory, temp
folders and build caches, cannot read what a rule closes, and reach no network
but this machine's own ports. A command that needs more asks for `unsandboxed`,
and the user answers. `--no-sandbox` turns it off; so does a system without one,
and each command then needs a yes or a rule.

The default mode is `auto`: reads, edits in the project and sandboxed commands
run without asking, and only what would leave them asks. It is a boundary, not a
judgement: no model decides whether a call is safe. Edits of git hooks, git's
config and the settings of keel or Claude Code ask too, and a link that leads out
of the project is followed before deciding. The other modes are `default` (asks
for each edit and command), `acceptEdits`, `plan` (reads only) and
`bypassPermissions`; `permission_mode` in the config or `--permission-mode`
chooses.

A project's `.keel/config.toml` came with the code, so it can only tighten:
providers, allow rules, the mode and the model wait until its folder is in
`trust` in your own config.

```toml
# ~/.config/keel/config.toml
model = "ollama/qwen4:35b-a3b-ud-q4_K_XL"
trust = ["~/work"]

[providers.ollama]
kind = "ollama"
base_url = "http://127.0.0.1:11435"   # any server; a loaded model keeps its context

[permissions]
deny = ["Read(~/private/**)"]

[sandbox]
writable = ["~/scratch"]
```

Some local models write a tool call out as text. When a reply is nothing but
calls to tools keel offered, keel makes the calls, under the same rules.

Under Irie, a `generic` profile runs it; keel asks the terminal for bracketed
paste while its prompt waits, which is how Irie knows it may paste a task:

```toml
[profiles.keel]
harness = "generic"
command = "keel"
args = ["--model", "ollama/qwen4:35b-a3b-ud-q4_K_XL", "--permission-mode", "auto"]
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

Copyright 2026 Irie People. Under either the [MIT licence](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), as you choose. The crates it builds on, and
their licences, are in [THIRD_PARTY.md](THIRD_PARTY.md).
