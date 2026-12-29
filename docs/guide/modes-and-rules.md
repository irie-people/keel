# Modes and rules

Decide what keel may do without asking you, and what it may never do.

## Try it

```toml
# ~/.config/keel/config.toml
permission_mode = "auto"

[permissions]
allow = ["Bash(cargo test:*)"]
deny = ["Read(~/private/**)"]
```

```sh
keel --permission-mode plan
```

## Modes

| Mode | What runs without asking |
| --- | --- |
| `auto` (default) | Reads, edits in the project or temp folders, sandboxed commands |
| `acceptEdits` | Reads, edits in the project, sandboxed commands |
| `default` | Reads, and commands that only read |
| `plan` | Reads only; everything else is refused |
| `bypassPermissions` | Everything that no `deny` or `ask` rule stops |

Choose with `--permission-mode` or `permission_mode` in your config. At the
prompt, `/mode` shows the mode and `/mode NAME` changes it. Kebab and snake
spellings, and `bypass`, are accepted too.

The mode is a boundary, not a judgement: no model decides whether a call is safe.
In `auto` and `acceptEdits`, writes in your home folder (or above it) still ask.

## Rules

Rules use Claude Code's syntax, in three lists: `allow`, `ask` and `deny`.

| Form | Covers |
| --- | --- |
| `Bash` or `Bash(*)` | Every command |
| `Bash(git push:*)` | Commands that start with `git push` |
| `Read(~/private/**)` | `Read`, `Grep`, `Glob`, `LS` on those paths |
| `Edit(src/**)` | `Edit`, `Write`, `MultiEdit`, `ApplyPatch` on those paths |
| `WebFetch(domain:example.com)` | That host and its subdomains |
| `mcp__server`, `mcp__server__*` | Every tool of that MCP server |
| `mcp__server__tool` | One MCP tool |

Paths: `//x` is from the filesystem root, `~/x` from home, `/x` from the settings
file's project, `./x` and `x/y` from the working folder, and a bare name matches
at any depth. `*` stays inside one name and `**` crosses folders. Matching
ignores case on macOS.

## Where rules come from

1. `[permissions]` in your config (and a project's `.keel/config.toml`)
2. `~/.claude/settings.json`
3. the project's `.claude/settings.json`
4. each `--settings FILE`, which you can give more than once

`claude_settings = false` under `[permissions]` drops files 2 and 3. A project's
machine-local Claude Code settings are not read.

A project's `.keel/config.toml` can only add `ask` and `deny` rules until you
trust its folder; see [config](config.md). The allow rules of an untrusted
project's settings wait too. Its `deny` and `ask` rules hold.

A broken `deny` or `ask` rule, or a settings file that is not valid JSON, stops
keel. A broken `allow` rule is only a note.

## Which wins

`deny` beats `ask`, and both beat everything else. Writing to `.git`, `.claude`,
`.keel`, keel's config folder, `--settings` files or MCP files asks, except in
`bypassPermissions` or `plan`. Then `plan` refuses anything but reads. Then
`allow` rules apply: every command on a line must be allowed or read-only, and a
line keel cannot read is never allowed by a rule. Then the mode decides.

A `deny` also hides matching files from search results, and a `deny` of a whole
tool removes that tool.

## Answering a question

A question shows the command or file in full. Type `y` for once, `a` for calls
like this one for the rest of the session, `n` to refuse, or any other text to
refuse and tell the model why. Enter alone does nothing.

The `a` rule is narrow where it can be: a prefix for common read-only commands
and `cargo`, `git`, `gh` and `docker` checks, else the exact command; a folder
for files; a host for `WebFetch`; else the whole tool. It is offered by name.

`/permissions` lists the rules in force, including the session's "always" ones.

## Not yet

- Ctrl-C at a permission question refuses that one call; the turn goes on.
- "Always" lasts for the session and is not saved to your config.
- `/permissions` shows rules but cannot change them.
- `bypassPermissions` holds nothing back for commands beyond your rules.
- Commands are read as bash would read them, not dash.
- A wrapper option keel does not know can hide a command from a `deny` rule.
