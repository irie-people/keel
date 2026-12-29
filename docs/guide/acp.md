# ACP

Run keel inside an editor that speaks the Agent Client Protocol.

## Try it

```sh
keel acp --model ollama/qwen4:35b
```

In your editor, add a custom agent whose command is `keel` with the argument
`acp`. The editor starts it and talks over stdio.

## Before you start

- Set up a model and its credentials as for the terminal; see
  [Start](start.md).
- Your config, rules, hooks and skills apply in the editor too; see
  [Config](config.md).
- The sandbox applies as at the terminal; see [Sandbox](sandbox.md).

If the editor cannot find `keel`, give it the full path of your built binary.
How you add an agent differs from editor to editor; its own help says where.

## What works

- New sessions, and `load`, `resume`, `list` and `close` of stored ones.
  `load` replays the history; a stored session reopens only in its own folder.
- Prompts with text, links, embedded files and PNG, JPEG, GIF or WebP images.
- Streamed replies, thoughts and tool calls; cancel.
- Modes: Ask (`default`), Accept edits (`acceptEdits`), Auto and Plan. Bypass is
  offered only if the session opened in it.
- Permission questions in the editor: allow once, reject, or "allow ... for this
  session" when there is a rule short enough to show.
- Your slash commands and skills as the editor's commands, and context and cost.
- MCP servers the editor sends (stdio or HTTP).

`keel acp` takes the session flags: `-m`/`--model`, `--permission-mode`,
`--settings`, `--mcp-config`, `--agent`, `--no-sandbox`, `--no-hooks`,
`--no-checkpoints`, `--no-mcp`, `--effort`, `--max-tokens`, `--show-thinking`,
`-v`/`--verbose`, and `-h`/`--help`. It ends when the editor closes stdin, with exit
code 0, or 1 on an error.

## Not yet

- Protocol version 1 only, over stdio.
- keel does not use the editor's file or terminal methods; it reads and runs
  things itself.
- No sign-in method, no audio and no `systemPrompt`.
- keel's own slash commands, such as `/rewind` and `/mode`, are not offered.
