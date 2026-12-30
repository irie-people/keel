# Sources

The specifications and public documentation read while keel's code was written
in this round. No text was copied from them. Where a licence matters, the table
gives it.

Ideas came from other harnesses too: [ROADMAP.md](ROADMAP.md) names, round by
round, which came from Claude Code, T3 Code and Crush. None of their code or
prompt text is in keel.

Days are UTC.

## keel-acp

| URL | Read | Used for |
| --- | --- | --- |
| <https://agentclientprotocol.com/llms.txt> | 2026-12-29 | The list of pages |
| <https://agentclientprotocol.com/protocol/v1/initialization.md> | 2026-12-29 | Behaviour, names, error codes |
| <https://agentclientprotocol.com/protocol/v1/authentication.md> | 2026-12-29 | Sign-in |
| <https://agentclientprotocol.com/protocol/v1/session-setup.md> | 2026-12-29 | New and loaded sessions |
| <https://agentclientprotocol.com/protocol/v1/session-list.md> | 2026-12-29 | Listing sessions |
| <https://agentclientprotocol.com/protocol/v1/session-modes.md> | 2026-12-29 | Modes |
| <https://agentclientprotocol.com/protocol/v1/slash-commands.md> | 2026-12-29 | Commands |
| <https://agentclientprotocol.com/protocol/v1/prompt-turn.md> | 2026-12-29 | A turn |
| <https://agentclientprotocol.com/protocol/v1/content.md> | 2026-12-29 | Content blocks |
| <https://agentclientprotocol.com/protocol/v1/tool-calls.md> | 2026-12-29 | Tool calls and permission |
| <https://agentclientprotocol.com/protocol/v1/cancellation.md> | 2026-12-29 | Cancel |
| <https://agentclientprotocol.com/protocol/v1/error.md> | 2026-12-29 | Errors |
| <https://agentclientprotocol.com/protocol/v1/transports.md> | 2026-12-29 | Stdio |
| <https://agentclientprotocol.com/protocol/v1/extensibility.md> | 2026-12-29 | Extension fields |
| <https://agentclientprotocol.com/protocol/v1/session-delete.md> | 2026-12-29 | Deciding what to leave out |
| <https://agentclientprotocol.com/protocol/v1/session-titles.md> | 2026-12-29 | Deciding what to leave out |
| <https://agentclientprotocol.com/protocol/v1/session-config-options.md> | 2026-12-29 | Deciding what to leave out (read in part) |
| <https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/main/schema/v1/schema.json> | 2026-12-29 | Field names (Apache-2.0; not copied) |
| <https://raw.githubusercontent.com/agentclientprotocol/agent-client-protocol/main/schema/v1/meta.json> | 2026-12-29 | Method names (Apache-2.0; not copied) |

## keel-tools

| URL | Read | Used for |
| --- | --- | --- |
| <https://docs.rs/crate/similar/3.2.1/source/src/udiff.rs> | 2026-12-29 | Hunk headers, empty ranges, the no-line-break marker |

## keel-ext

| URL | Read | Used for |
| --- | --- | --- |
| <https://code.claude.com/docs/en/skills.md> | 2026-12-29 | Skills |
| <https://code.claude.com/docs/en/slash-commands.md> | 2026-12-29 | Commands (served the same page) |
| <https://code.claude.com/docs/en/sub-agents.md> | 2026-12-29 | Agent files |

## keel-hooks

| URL | Read | Used for |
| --- | --- | --- |
| <https://code.claude.com/docs/en/hooks.md> | 2026-12-29 | Matchers, handler fields, input, exit codes, timeouts, JSON fields |
| <https://code.claude.com/docs/en/hooks-guide.md> | 2026-12-29 | Searched; nothing more taken |

## keel-agent

| URL | Read | Used for |
| --- | --- | --- |
| <https://code.claude.com/docs/en/hooks.md> | 2026-12-29 | Event field names, matcher targets, what a decision means |
| <https://code.claude.com/docs/en/hooks> | 2026-12-29 | `StopFailure`, `Interrupt` and the reasons of `SessionEnd` |

## keel-cli

| URL | Read | Used for |
| --- | --- | --- |
| <https://code.claude.com/docs/en/cli-reference> | 2026-12-29 | That piped input goes with a `-p` task |

## keel-mcp

As a client:

| URL | Read | Used for |
| --- | --- | --- |
| <https://modelcontextprotocol.io/llms.txt> | 2026-12-29 | The list of pages |
| <https://modelcontextprotocol.io/specification/2026-07-28.md> | 2026-12-29 | Overview |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/index.md> | 2026-12-29 | `_meta`, `resultType`, error codes |
| <https://modelcontextprotocol.io/specification/2026-07-28/changelog.md> | 2026-12-29 | What changed in this revision |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning.md> | 2026-12-29 | Choosing a revision, fallback |
| <https://modelcontextprotocol.io/specification/2026-07-28/server/discover.md> | 2026-12-29 | Choosing a revision, fallback |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio.md> | 2026-12-29 | Stdio transport |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http.md> | 2026-12-29 | HTTP transport |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/subscriptions.md> | 2026-12-29 | Subscriptions |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation.md> | 2026-12-29 | Cancellation |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr.md> | 2026-12-29 | Multi round-trip requests |
| <https://modelcontextprotocol.io/specification/2026-07-28/server/tools.md> | 2026-12-29 | Tools |
| <https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/pagination.md> | 2026-12-29 | Pagination |
| <https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle.md> | 2026-12-29 | The older handshake |
| <https://modelcontextprotocol.io/specification/2025-11-25/basic/transports.md> | 2026-12-29 | The older transports |
| <https://docs.rs/reqwest/latest/reqwest/redirect/struct.Attempt.html> | 2026-12-29 | Redirect status |

As a server:

| URL | Read | Used for |
| --- | --- | --- |
| <https://modelcontextprotocol.io/llms.txt> | 2026-12-29 | The list of pages |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/index.md> | 2026-12-29 | Message shape |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning.md> | 2026-12-29 | Revisions |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio.md> | 2026-12-29 | Stdio transport |
| <https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/cancellation.md> | 2026-12-29 | Cancellation |
| <https://modelcontextprotocol.io/specification/2026-07-28/server/discover.md> | 2026-12-29 | Discovery |
| <https://modelcontextprotocol.io/specification/2026-07-28/server/tools.md> | 2026-12-29 | Tools |
| <https://modelcontextprotocol.io/specification/2026-07-28/server/utilities/caching.md> | 2026-12-29 | Caching |
| <https://modelcontextprotocol.io/specification/2026-07-28/changelog.md> | 2026-12-29 | What changed in this revision |
| <https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle.md> | 2026-12-29 | The older handshake |

## keel-store

| URL | Read | Used for |
| --- | --- | --- |
| <https://sqlite.org/fts5.html> | 2026-12-29 | Quoted strings and barewords, `snippet()`, `bm25()` |

## keel-exec

| URL | Read | Used for |
| --- | --- | --- |
| <https://www.iana.org/assignments/iana-ipv4-special-registry/iana-ipv4-special-registry-1.csv> | 2026-12-29 | Addresses `WebFetch` refuses |
| <https://www.iana.org/assignments/iana-ipv6-special-registry/iana-ipv6-special-registry-1.csv> | 2026-12-29 | Addresses `WebFetch` refuses |

The APIs of htmd 0.6.1 and reqwest 0.13.5 were read in their published source.

## keel-swarm

| URL | Read | Used for |
| --- | --- | --- |
| <https://git-scm.com/docs/git-worktree> | 2026-12-29 | Worktrees |
| <https://git-scm.com/docs/git-status> | 2026-12-29 | Whether an agent changed anything |
| <https://git-scm.com/docs/git-rev-parse> | 2026-12-29 | Finding the repository |
| <https://git-scm.com/docs/git-config> | 2026-12-29 | Settings |
| <https://git-scm.com/docs/git> | 2026-12-29 | Environment and options |

## keel-checkpoint

| URL | Read | Used for |
| --- | --- | --- |
| <https://git-scm.com/docs/gitignore> | 2026-12-29 | The ignore rules, which keel reads itself |
| <https://git-scm.com/docs/git-fast-import> | 2026-12-29 | Storing files: marks, `--done`, `--depth` |
| <https://docs.rs/rustix/1.1.6/rustix/fs/> | 2026-12-29 | Reaching a file from an open folder, never through a link |

Also the `git help` pages of git 2.56.1: `git`, `update-index`, `update-ref`,
`check-ignore`, `checkout-index`, `config` and `gitattributes`. And the sources
of three crates keel builds on, for how a rule line is matched and a name is
composed: `ignore` 0.4.35, `globset` 0.4.22 and `icu_normalizer` 2.4.0.

How git itself behaves was found by running git 2.54.0 and 2.56.1 on made-up
folders. None of git's own code was read.

## keel-policy

No web page and no outside code.
