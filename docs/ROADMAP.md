# keel: what makes it better, in order

The owner, 2026-12-29: better for us than Claude Code; "max composable usable
with any provider, but lets first set it up for ourself using local irie";
"local first mentality"; ideas from Claude Code, T3 Code and Crush; and "keel is
independant of irie although used in irie".

## Where it wins

Most of the owner's sessions run a local model through Claude Code, whose prompt
was made for another model. On one shared local server every prompt token is time
for every session, so a small harness wins twice. Keel's fixed prompt and tools
take about 3,000 tokens, instruction files aside; keep them under 4,000.

`tools/harness_bench.py` gives both harnesses the same tasks on the same local
model. First pairs, 2026-12-29 (three easy tasks, one run each, on a busy
server, so a direction and not a result):

| task | Claude Code | keel |
|---|---|---|
| stock | pass, 48.7k tokens in | pass, 18.3k |
| contacts | pass, 78.9k | pass, 18.2k |
| durations | pass, 66.5k | pass, 24.6k |

The full run (13 tasks, five of them hard, twice) waits for a quiet server. The
gate from then on: no round ships that passes fewer tasks than Claude Code does
on the same model.

## Rules for every round

- Composable: a part is a trait in keel-core and a crate that fills it.
  keel-cli alone knows which are plugged in. Nothing in keel knows about Irie;
  Irie uses what any host could.
- Local first: the default model is a local one, nothing needs an account, and a
  feature that works only with one vendor's API is an extra.
- Never emulate a permission mode a model or host lacks; say it is missing.
- Ideas, not text: Crush's licence (FSL) forbids competing use of its code.
  T3 Code is MIT; name it in THIRD_PARTY.md if code is ever taken.

## Rounds

1. **Safe without asking** (built 2026-12-29). Permission rules, the sandbox,
   projects that can only tighten, one shared local model.
2. **At home in a host.** Hooks in Claude Code's dialect (PreToolUse, Stop,
   Notification and the rest), read from `--settings`, so a host such as Irie
   sees working, needs you and done, and can hold a call. Skills and custom
   agents, listed by name and loaded on demand. Then an Irie adapter for keel.
   From Claude Code.
3. **Drivable by anything.** `keel acp` on stdio, for Zed, T3 Code and other ACP
   clients. MCP both ways: a client for servers, and `keel mcp` that offers
   launch, wait and read to other agents. A stream that resumes from an event's
   sequence number; the log already has them. From T3 Code.
4. **Many hands.** The Task tool, subagents in worktrees, a model per role.
   Checkpoints per turn under hidden refs, rewind, and review to pull request.
   From T3 Code and Claude Code.
5. **A pleasure to use.** The real terminal UI. From Crush, once its research is in.

## Known gaps

- "Always" at a prompt allows the whole tool for the session; it should allow
  the command that was asked about.
- A project's machine-local Claude Code settings file is not read.
- A rule that closes a folder by its full path, inside the project, can be got
  round by a command that renames the folder above it. Bare names (`secrets`,
  `.env`) and anything outside the project cannot.
- `ps`, `git init` and `git config` do not run in the sandbox (setuid, and a
  config that can name programs to run); they need `unsandboxed`.
- The sandbox is macOS only. Elsewhere every command asks.
- A vague task sends a local model searching: one session made 38 calls before
  it asked what was meant. The loop should notice and ask sooner.
