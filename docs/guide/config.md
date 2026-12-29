# Config

One TOML file sets keel's defaults; a project may add to it.

## Try it

```toml
# ~/.config/keel/config.toml
model = "ollama/qwen4:35b-a3b-ud-q4_K_XL"
trust = ["~/work"]

[aliases]
fast = "ollama/qwen4:35b"

[providers.local]
kind = "open_ai_compat"
base_url = "http://127.0.0.1:8080/v1"
```

## Files and order

1. Your file: `~/.config/keel/config.toml`
2. The project's nearest `.keel/config.toml`, over it
3. The command line, over both

A missing file is empty; a broken one stops keel. Lists (rules, hooks, folders)
add up, and maps merge by name. Inside `[sandbox]`, `[subagents]`,
`[checkpoints]` and `[context]`, a file on top changes only the keys it sets, and
`sandbox.writable` adds up.

## Trust

A project's file came with the code. Until its folder is in `trust` in **your**
file, only `effort`, `max_tokens`, `show_thinking`, `[context]` and
`permissions.ask` and `deny` are read. `trust` entries must be absolute or start
with `~`. Trust also lets a project's `.mcp.json`, `.keel` skills and settings
allow rules and hooks count.

## Keys

| Key | Meaning |
| --- | --- |
| `model` | Default model |
| `effort` | `low`, `medium`, `high`, `xhigh`, `max` |
| `permission_mode` | See [modes](modes-and-rules.md) |
| `max_tokens` | Reply cap (16000) |
| `show_thinking` | Show thinking |
| `trust` | Trusted folders |
| `[aliases]` | Your names for models; `keel models` lists them all |
| `[providers.NAME]` | `kind` and its settings, below |
| `context.compact_at` | Fraction full at which to compact (0.75) |
| `permissions.allow`, `ask`, `deny` | Rules |
| `permissions.claude_settings` | Read Claude Code's settings (true) |
| `sandbox.enabled`, `network`, `writable` | See [sandbox](sandbox.md) |
| `[[hooks.EVENT]]` | See [hooks](hooks.md) |
| `[mcp_servers.NAME]` | See [MCP](mcp.md) |
| `extensions.dirs`, `listing_tokens` | See [skills](skills-and-commands.md) |
| `subagents.*` | See [agents](agents.md) |
| `checkpoints.*` | See [checkpoints](checkpoints.md) |
| `tools.extra` | `MultiEdit`, `ApplyPatch` |
| `tools.inline_tokens` | Room for inline MCP tools (300) |

## Providers

`anthropic` and `ollama` exist without being named.

| `kind` | Settings |
| --- | --- |
| `anthropic` | `base_url`, `api_key_env` |
| `ollama` | `base_url`, `num_ctx`, `think`, `at_once` |
| `open_ai_compat` | `base_url` (needed), `api_key_env`, `at_once` |

Ollama's address is `base_url`, else `OLLAMA_HOST`, else
`http://127.0.0.1:11434`. `num_ctx` defaults to what the model is loaded with,
else 65,536.

`at_once` is how many requests the server answers at once. Every keel on this
machine waits in one line of that many places, so a local model is not asked for
more than it can serve. Unset means 4 for Ollama and no line for the other kind;
`0` means no line.

## Environment

| Variable | Use |
| --- | --- |
| `KEEL_HOME` | Moves config and data |
| `KEEL_MODEL` | Like `--model` |
| `KEEL_LOG` | Log filter |
| `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` | Claude |
| `OPENAI_API_KEY` | OpenAI-compatible servers |
| `OLLAMA_HOST` | Ollama's address |
| `NO_COLOR`, `TERM` | Colour |

## Command line files

`--settings FILE` adds a Claude Code style settings file, and `--mcp-config FILE`
adds MCP servers.

## Not yet

- A file on top cannot put a key of `[sandbox]`, `[subagents]`, `[checkpoints]`
  or `[context]` back to its default: a key left out and a key set to its default
  read the same.
- There is no command that shows the merged config.
