# Start

Build keel, type a first prompt, and pick the model that answers it.

## Try it

```sh
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
cargo build --release
./target/release/keel -p "explain this repo"
```

The first line suits a Mac with Homebrew's rustup; use whatever puts `cargo` on
your `PATH`. keel is one binary, `target/release/keel`.

## Ways to run it

| Command | What happens |
| --- | --- |
| `keel` | A prompt you type at, turn after turn |
| `keel "fix the failing test"` | The same, with that task sent first |
| `keel -p "list the TODOs"` | One answer on stdout, then exit |
| `keel -m opus` | Use a model you name |

`--help` and `--version` (`-h`, `-V`) print and exit. A task whose first word is
a subcommand name, such as `models`, needs quotes around the whole task.

## Choosing a model

Name one with `-m` or `--model`, or with `KEEL_MODEL`. A model is one of:

- an alias: `opus`, `sonnet`, `haiku`, `fable`, or one you define
- `provider/model`, for example `ollama/qwen4:35b`
- a bare id, which goes to the `anthropic` provider

keel takes the first of these that is set: `--model` or `KEEL_MODEL`, the
model a resumed session was using, the agent's `model`, then `model` in your
config. With none of them it picks, local first: the model Ollama has loaded,
else the first Ollama model that can call tools, else `opus` if you have Claude
credentials. Otherwise it stops and says what to set.

`keel models` lists the models keel knows, with windows, output limits and
prices, and then the aliases.

```sh
keel models
keel -m ollama/qwen4:35b-a3b-ud-q4_K_XL
```

## Effort and length

- `--effort LEVEL`: `low`, `medium`, `high`, `xhigh` or `max`. Without it, keel
  asks for `high` on a model that supports effort.
- `--max-tokens N`: the most a reply may hold. Default 16000.
- `--show-thinking`: show the model's thinking.

## Credentials

Local models need none. Claude models need one of these, tried in this order:

1. `ANTHROPIC_API_KEY`
2. `ANTHROPIC_AUTH_TOKEN`
3. a sign-in with `ant auth login` (a Console account)

keel never uses a Claude subscription sign-in. An OpenAI-compatible server gets
its key from `OPENAI_API_KEY`, or the variable you name (see
[config](config.md)).

## Where keel keeps its files

| What | Where |
| --- | --- |
| Your config, skills, commands, agents | `~/.config/keel/` |
| Sessions | `~/.local/share/keel/sessions/` |
| Log | `~/.local/share/keel/keel.log` |
| Long command output | `~/.local/share/keel/spill/` |
| Subagent worktrees | `~/.local/share/keel/worktrees/` |
| File checkpoints | `~/.local/share/keel/checkpoints/` |

Set `KEEL_HOME` to move both: config goes to `$KEEL_HOME/config`, the rest to
`$KEEL_HOME`. `-v` (`--verbose`) writes debug lines to the log, and `KEEL_LOG`
sets a filter.

## At the prompt

- `/help` lists keel's commands and yours.
- A line ending in `\` continues on the next. A paste keeps its lines.
- While it works, type and press Enter to tell it something. Ctrl-C stops it.
- Ctrl-D, Ctrl-C twice, `/exit`, `/quit` or `/q` leaves.
- On leaving, keel prints `keel --resume <id>` to pick the session up again.
- Colour is off when `NO_COLOR` is set or `TERM` is `dumb`.

## Not yet

- Text you type while a turn runs is not shown until the turn ends.
- A task that begins with a subcommand's name needs quotes:
  `keel "models are slow today"`.
- There is no full-screen interface and no sign-in command of keel's own.
- keel does not use a Claude subscription and never will.
