# Print and scripts

Run keel once from a script, and read the answer as text or JSON.

## Try it

```sh
keel -p "list the TODOs"
git diff | keel -p "write a commit message for this diff"
keel -p --output-format json "list the TODOs"
```

## Print mode

`-p` (`--print`) runs one turn and exits. With no task, all of standard input is
the task. With a task as an argument, what is piped in goes to the model after
the task, under a line that says it came on standard input. The answer goes to
stdout; everything else goes to stderr. Your commands and skills work; keel's own
slash commands, such as `/status`, are not run.

Nobody can answer a question, so it is refused and the model is told. Allow what
the script needs with rules or `--permission-mode`.

Without `-p`, piped input is read line by line: each line is a prompt, and keel's
slash commands work.

## Piped input beside a task

keel waits 3 seconds for the first byte. A program that starts keel may leave its
input open and write nothing; then the task goes alone, and a note on stderr says
so. Once a byte has come, keel reads to the end of the input, however long that
takes.

| You want | Do this |
| --- | --- |
| No wait at all | `keel -p "task" < /dev/null` |
| To wait for a slow command | `(echo "task"; slow-command) \| keel -p` |

From a program, give keel no standard input (in Python,
`stdin=subprocess.DEVNULL`) unless you mean to write to it.

## Output

`--output-format` needs `-p`: `text` (default), `json` or `stream-json`.

`json` writes one object; `stream-json` writes each stored event as a line (with
`seq`, `ts` and `kind`), then the same object as the last line.

| Field | Meaning |
| --- | --- |
| `kind` | `"result"` |
| `session` | Id, or null |
| `reason` | How the turn ended |
| `is_error` | True unless `reason` is `completed` |
| `result` | The last answer |
| `usage` | `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens` |
| `cost` | Dollars as a string, or null if unknown |
| `model_calls` | Calls to the model |
| `error` | Present only when it failed |

It may also carry `model`, `mode`, `turns`, `session_usage`, `session_cost`,
`context_tokens` and `context_window`.

`reason` is one of `completed`, `interrupted`, `error`, `max_turns`, `refusal`,
`stuck` or `stopped`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | The turn completed |
| 1 | It ended any other way |
| 2 | keel could not start (bad flags, no model, no task) |
| 130 | Interrupted twice |

A signal gives 128 plus its number: 129 (HUP), 130 (INT), 143 (TERM).

## Not yet

- A resumed session's `stream-json` has no opening `session_started` line.
- There is no way to answer a permission question from a script.
- Piped input has no size limit of keel's own; too much fails at the model.
- Beside a task, input whose first byte takes over 3 seconds is left out.
