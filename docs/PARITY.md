# Parity with Claude Code

What we use in Claude Code, and where keel stands (2026-12-29). *Built* is on
main. *In work* is a package of the current round. *Planned* names its round in
[ROADMAP.md](ROADMAP.md). A row is done when a test or a real session shows it.

## Working

| In Claude Code | keel |
|---|---|
| Read, Write, Edit, Glob, Grep, LS, Bash, todo list | Built |
| Background commands, web fetch | Built |
| Web search | Planned, 3: through an MCP server first |
| Images in a prompt | Planned, 5; the providers send them already |
| Notebooks | Not planned until someone needs them |
| Instruction files (CLAUDE.md, AGENTS.md) | Built, with KEEL.md |
| Skills, slash commands, custom agents | Built: from keel's folders, a trusted project's, and those the config lists |
| Plugins | Planned, 3: a folder that holds skills, commands, agents, hooks and servers |
| Asking the user a question with choices | Planned, 5 |

## Permissions

| In Claude Code | keel |
|---|---|
| Rules (allow, ask, deny), read from its settings files | Built |
| Modes: default, accept edits, plan, bypass | Built |
| Auto mode | Built, and the default. Rules and the sandbox decide, not a model |
| Sandboxed commands | Built, on macOS |
| "Always" for the command asked about, not the whole tool | Built, for the session; nothing is saved to disk |
| Hooks | Built, in the same dialect: hooks that run a command |
| The rules in force, shown in a session | Built: `/permissions`; changing them is done in the files |

## Sessions

| In Claude Code | keel |
|---|---|
| Resume, continue, a log of every session | Built |
| Fork, search | Built |
| Compaction, by itself and on request | Built |
| Rewind, checkpoints | Built |
| A message in the middle of a turn | Built; pasting several lines then is planned, 5 |
| Memory files | Planned, 6 |
| A name, a session id chosen by the host, a system prompt added to | Planned, 9: the host needs them |

## Many agents

| In Claude Code | keel |
|---|---|
| Subagents, also in a worktree | Built |
| A model for each kind of work | Planned, 4 |
| MCP servers | Built, both ways: tools over stdio and HTTP. A server that needs a sign-in is not |
| Teams of agents with a shared task list | Planned, 8 |

## For programs

| In Claude Code | keel |
|---|---|
| Print mode | Built |
| JSON and stream-JSON output | Built |
| An editor's protocol | Built: ACP |
| A host can see working, waiting for you and done | Planned, 9; hooks first |
| A budget in money or turns | Planned, 7 |

## Ours, and not in Claude Code

| | keel |
|---|---|
| Any provider, a local model by default, no account | Built |
| A fixed prompt under 4,000 tokens | Built: about 3,800 by keel's own count, a byte every three, in auto mode with the sandbox and 300 skills, and 3,900 with MCP servers; tests hold the sum and each part |
| Tool calls a model wrote as text | Built |
| Handoff notes without a model | Built, for compactions; handing on to a new session is planned, 6 |
| Recall | Built |
| A line for the model, the ledger | Planned, 7 |
| A hive | Planned, 8 |
