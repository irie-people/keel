# Sandbox

On macOS, shell commands run fenced in, so most of them need no question.

## Try it

```toml
# ~/.config/keel/config.toml
[sandbox]
writable = ["~/scratch"]
network = false
```

Then ask keel to run your tests: they run without a prompt. Ask it to push to a
remote: it has to ask you to run outside the sandbox.

## What a command may do

It runs under Seatbelt (`sandbox-exec`) and:

- writes only to the working folder, temp folders, `/dev`, the git folder, build
  caches, and your `writable` folders
- cannot write `.git/hooks`, `.git/config`, `.claude`, `.keel`, the files that
  grant permission, keel's own config and data folders, or paths your `deny`
  rules close for `Edit`
- cannot read paths your `deny` rules close for `Read`
- reaches no network except this machine's own ports
- cannot use `open`, Apple events, the keychain or `launchd`

The build caches are `~/Library/Caches`, `~/.cache`, `~/.cargo/registry`,
`~/.cargo/git`, `~/go/pkg` and `~/.npm/_cacache`. If the working folder is your
home folder or above it, it is not writable.

## Settings

| Key under `[sandbox]` | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Use the sandbox when the system has one |
| `network` | `false` | Allow the network, and Unix sockets |
| `writable` | `[]` | More folders to write; relative ones are in the project |

`--no-sandbox` turns it off for one run. Without a sandbox, each command needs a
"yes" or a rule, except commands that only read. `/status` says whether it is on.

## Leaving it

When a command fails because of the fence, the model may retry it with
`unsandboxed`. keel asks you first ("May it run this outside the sandbox?").
Your "always" answers do not cover those calls; written `allow` rules do.

## The command's environment

Each call is a fresh shell (`/bin/bash`, else `/bin/sh`) with stdin closed.
Variables starting with `ANTHROPIC_`, `OPENAI_`, `AWS_SECRET`, `AWS_SESSION`,
`GITHUB_TOKEN`, `GH_TOKEN`, `NPM_TOKEN` or `KEEL_` are removed. Pagers are off,
git does not prompt, colour is off, and git's `safe.bareRepository` is
`explicit`. Hooks and the MCP servers keel starts get the same removals (see
[MCP](mcp.md)).

## Not yet

- The sandbox is macOS only. On Linux there is none.
- It does not nest: inside another sandbox there is none, and a command that
  starts a sandbox of its own fails in it. keel then names the flag that helps,
  as for a Swift build.
- With `network = false`, tools that use a Unix socket, such as `tmux`,
  `ssh-agent` and Docker, fail inside it.
- Git refuses to use a bare repository that was not named explicitly.
