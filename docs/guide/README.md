# The keel user's guide

One page for each thing keel does, in reading order.

## Try it

```sh
keel                      # start a prompt in your project
keel -p "list the TODOs"  # ask once, read the answer, done
```

## The pages

| Page | What it covers |
| --- | --- |
| [Start](start.md) | Build, first prompt, choosing a model, credentials, files |
| [Modes and rules](modes-and-rules.md) | Permission modes and allow, ask and deny rules |
| [Sandbox](sandbox.md) | Where commands run and what leaving it takes |
| [Tools](tools.md) | The built-in tools and when each one asks |
| [Skills and commands](skills-and-commands.md) | Skills and your own slash commands |
| [Agents](agents.md) | Subagents, agent files and `--agent` |
| [Hooks](hooks.md) | Your programs that run at moments of a session |
| [MCP](mcp.md) | MCP servers, and keel as one |
| [ACP](acp.md) | Running keel inside an editor |
| [Checkpoints](checkpoints.md) | Rewinding the conversation and the files |
| [Sessions](sessions.md) | Resume, fork, compaction and search |
| [Print and scripts](print-and-scripts.md) | `-p`, JSON output and exit codes |
| [Config](config.md) | Every config key, environment variable and trust |

## New to keel

Read [Start](start.md) first, then
[Modes and rules](modes-and-rules.md) and [Sandbox](sandbox.md). Those three say
what keel may do on your computer. The other pages can wait until you need them.

## How to read a page

Each page says what the feature does for you, gives something to try, lists the
details, and ends with **Not yet**: what keel does not do today.

## Where else to look

- `keel --help`, and `--help` on each subcommand, list the flags.
- `/help` at the prompt lists the slash commands.

## Not yet

- The guide describes what the code does now. Plans are in
  [ROADMAP.md](../ROADMAP.md), and the comparison with Claude Code is in
  [PARITY.md](../PARITY.md).
- keel has no full-screen interface. The prompt is a line editor.
- The sandbox and checkpoints have been tested on macOS only.
