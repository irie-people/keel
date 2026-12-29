# keel

A coding-agent harness: the agent loop itself, in the family of Claude Code and
Codex CLI, not a control plane. One static Rust binary, `keel`, that runs any
model (Anthropic's Messages API, OpenAI-compatible servers, Ollama), keeps an
append-only session log you can resume, fork and rewind, spends tokens
carefully (byte-stable prompt prefix, compaction that rarely blocks), runs
subagents as a swarm, and reads a project's existing Claude Code setup:
CLAUDE.md, AGENTS.md, permission rules and hooks as they stand, and skills,
commands and agents from the folders you name. What works today keeps working.

keel is free for anyone to use, under MIT or Apache-2.0, and whole by itself. It
is also the engine that [Irie](https://github.com/irie-people/irie) is moving
to. How far it covers what we use in Claude Code is in
[docs/PARITY.md](docs/PARITY.md).

How to use it, a page for each thing it does, is in
[docs/guide](docs/guide/README.md).

The plan, the crate map and the rules are in [docs/HANDOFF.md](docs/HANDOFF.md).
The rules every contributor and agent follows are in [AGENTS.md](AGENTS.md).
The audit of 2026-12-13, what it found and changed, is in
[docs/AUDIT-2026-12-13.md](docs/AUDIT-2026-12-13.md).

## Where it stands

It runs. Since 2026-12-21 `keel` holds a working agent loop: a prompt in the
terminal (or `-p` print mode), streaming replies, the Read, Write, Edit, Glob,
Grep, LS, Bash and TodoWrite tools behind the permission modes, instruction
files with `@` imports (the project's CLAUDE.md and AGENTS.md and those of the
folders above it, your own CLAUDE.md, and a KEEL.md of yours in keel's config
folder), an append-only session log under `~/.local/share/keel/sessions` with
`--resume` and `--continue`, compaction, and two provider families: Anthropic's
Messages API and OpenAI-compatible servers, Ollama's native API included. Tried
end to end on a local Ollama model, alone and as an Irie `+keel` session.

Since 2026-12-29 it holds to permission rules and runs commands in a sandbox
(below), and a session has the rest of what it needs: hooks in Claude Code's
dialect, skills, slash commands and agents of your own, MCP servers, subagents
through the `Task` tool (in a git worktree when asked), copies of the files to
rewind to, search over the kept sessions, forks, JSON output for programs, and
two ways to be driven by another program: `keel acp` for an editor and
`keel mcp` for another agent. The TUI is a line editor, not the ratatui
viewport HANDOFF §4 describes. What comes next, and why, is in
[docs/ROADMAP.md](docs/ROADMAP.md).

## Running

```sh
keel                      # a prompt; the default model is the config's, else
                          # the one Ollama has loaded, else its first that
                          # can use tools, else opus
keel -m ollama/qwen4:35b-a3b-ud-q4_K_XL "explain this repo"
keel -p "list the TODOs"  # print mode: answer on stdout, exit 0 when done
keel -p --output-format json "list the TODOs"   # or stream-json, for programs
git diff | keel -p "review this"   # what is piped in goes after the task
keel --continue           # resume the newest session started here
keel --fork ID            # start from a copy of a session
keel rewind               # the prompts the newest session can go back to
keel rewind 2             # back to before prompt 2, the files too
keel sessions             # the sessions kept on this machine
keel sessions parser bug  # those that say these words
keel models               # the models keel knows, with windows and prices
keel agents               # the agents a session can hand a task to
keel acp                  # serve an editor (Agent Client Protocol) on stdio
keel mcp                  # serve keel's sessions to another agent as MCP tools
```

At the prompt, `/help` lists keel's own commands (`/rewind`, `/compact`,
`/mode`, `/permissions`, `/hooks`, `/mcp`, `/skills` and more) beside yours.

Skills, slash commands and agents are read from `skills/`, `commands/` and
`agents/` in keel's config folder, and from a project's `.keel/` once you trust
the project. Folders laid out the same way, Claude Code's among them, are read
when `extensions.dirs` in your config names them.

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
but this machine's own ports. Started in your home folder or above it, keel
opens no working directory for writing, so start it in a project. A command that
needs more asks for `unsandboxed`, and the user answers. `--no-sandbox` turns it
off; so does a system without one, and each command then needs a yes or a rule.

Commands, hooks and the MCP servers keel starts do not get keel's own
credentials: variables such as `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and
`GITHUB_TOKEN` are taken out of their environment. A server gets the ones its
entry names under `env`.

The default mode is `auto`: reads, edits in the project and sandboxed commands
run without asking, and only what would leave them asks. It is a boundary, not a
judgement: no model decides whether a call is safe. Edits of git hooks, git's
config and the settings of keel or Claude Code ask too, and a link that leads out
of the project is followed before deciding. The other modes are `default` (asks
for each edit and command), `acceptEdits`, `plan` (reads only) and
`bypassPermissions`; `permission_mode` in the config or `--permission-mode`
chooses.

A project's `.keel/config.toml` came with the code. Until its folder is in
`trust` in your own config, it can only tighten the rules (`ask` and `deny`) and
tune how the model is used (effort, the length of an answer, when to compact):
providers, allow rules, the mode, the model, hooks, MCP servers, more folders of
skills and the sandbox's settings wait for trust. Inside a section, a trusted
project changes only the keys it sets.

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
