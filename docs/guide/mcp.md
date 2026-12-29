# MCP

Give keel tools from MCP servers, or let another agent drive keel as one.

## Try it

```toml
# ~/.config/keel/config.toml
[mcp_servers.docs]
url = "https://example.com/mcp"

[mcp_servers.files]
command = "my-mcp-server"
args = ["--root", "."]
inline = ["search"]
```

```sh
keel       # then type /mcp
```

## Naming servers

Later sources win a name:

1. `[mcp_servers.NAME]` in your config
2. the project's nearest `.mcp.json`, if you trust its folder
3. each `--mcp-config FILE` (`{"mcpServers": {...}}`), which you can repeat
4. servers an editor asks for over ACP

| Key | Meaning |
| --- | --- |
| `type` | `stdio` or `http`; else from `command` or `url` |
| `command`, `args`, `cwd` | The program to start, and where |
| `env` | Added to its environment |
| `url`, `headers` | An HTTP server |
| `enabled` | `false` keeps the entry, off |
| `inline` | Tools listed to the model up front |
| `disabled_tools` | Tools never offered |
| `literal` | Take `${NAME}` as written |

`${NAME}` and `${NAME:-default}` are filled from your environment; a name with no
value is an error. `--no-mcp` starts none. A server has 30 s to start and a call
120 s; one that fails is noted and does not stop the session.

## How the model sees the tools

A tool is named `mcp__<server>__<tool>`. Those in `inline` are listed while they
fit `tools.inline_tokens` (default 300). Others are found with `FindTool` and
run with `CallTool`, so a big server costs little. Rules use the real name, such
as `mcp__docs__search`, or `mcp__docs` for all of a server.

`/mcp` shows each server as ready, did not start (and why) or switched off.

## Your keys and stdio servers

A stdio server is someone else's program, so it does not get keel's own
credentials: the variables a shell command loses (see [sandbox](sandbox.md)) are
taken out of its environment too. Hand one over by naming it in the entry:

```toml
[mcp_servers.issues]
command = "issues-mcp"
env = { GITHUB_TOKEN = "${GITHUB_TOKEN}" }
```

## keel as a server: `keel mcp`

`keel mcp` speaks MCP on stdio, so another agent can run keel sessions. It takes
the session flags (`--model`, `--permission-mode` and the rest).

| Tool | What it does |
| --- | --- |
| `launch` | Start an agent on a `prompt`, with `cwd`, `model`, `mode` |
| `send` | Steer a running turn, or start one |
| `wait` | Wait for the answer (60 s by default, 600 at most) |
| `read` | Page through a session's events |
| `stop` | Cancel the turn; `close` ends the session |

- Up to 8 sessions at once.
- `cwd` must be the server's folder or below it.
- A session may not have a looser mode than keel started in, and never
  `bypassPermissions`.
- Nobody is there to answer a question, so every one is refused.
- All sessions end when the client closes stdin.

## Not yet

- No OAuth sign-in, MCP prompts, resources or sampling.
- The old SSE transport is not supported.
- A server that dies stays failed for the session.
- Messages from a stdio server have no size limit.
- When every tool is inline, there is no `FindTool`.
- A `keel mcp` started as a server of another keel does not get `KEEL_HOME`
  unless its entry names it.
