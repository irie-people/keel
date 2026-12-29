# Hooks

Run your own programs at moments of a session, to check, block or add context.

## Try it

```toml
# ~/.config/keel/config.toml
[[hooks.PreToolUse]]
matcher = "Bash"
hooks = [{ type = "command", command = "cat >> /tmp/keel-calls.log" }]
```

```sh
keel -p "list the files here"
```

`/hooks` shows the hooks of the session.

## Where they come from

The `[[hooks.EVENT]]` tables of your config, and the `hooks` of the settings files
named in [modes and rules](modes-and-rules.md), in Claude Code's shape. A project
you do not trust cannot add any. `disableAllHooks: true` in a settings file that
counts turns every hook off, keel's config ones too. `--no-hooks` turns them off
for one run.

## Events

| Event | When | Matcher is compared with |
| --- | --- | --- |
| `SessionStart` | A session starts or resumes | `startup` or `resume` |
| `UserPromptSubmit` | You sent a prompt | (none) |
| `PreToolUse` | Before a call is judged | Tool name |
| `PermissionRequest` | Before keel asks you | Tool name |
| `PostToolUse` | A call ran | Tool name |
| `PostToolUseFailure` | A call failed | Tool name |
| `Notification` | keel waits for you | `permission_prompt` |
| `PreCompact` | Before compaction | `manual` or `auto` |
| `Stop` | The turn is about to end | (none) |
| `StopFailure` | The turn gave up | The error, below |
| `Interrupt` | The turn was cut short | `user` or `system` |
| `SubagentStart` | A subagent starts | Agent name |
| `SubagentStop` | A subagent is about to end | Agent name |
| `SessionEnd` | The session ends | `prompt_input_exit` or `other` |

Every prompt the hooks saw ends in exactly one of `Stop`, `StopFailure` or
`Interrupt`, so a program that watches through hooks always learns that keel
stopped working.

- `StopFailure` comes when the model could not be reached, declined, or the turn
  ran into one of keel's limits. Its error is `rate_limit`,
  `authentication_failed`, `server_error`, `invalid_request`, `model_not_found`
  or `unknown`.
- `Interrupt` is `user` when you stopped the turn and `system` when a hook did.
- `SessionEnd` is `prompt_input_exit` when you leave at the prompt of a terminal,
  and `other` for the rest: print mode, piped input, a signal.

A matcher that is absent, empty or `*` matches all. Names split on `|` or `,`
match exactly; anything else is a regular expression. A broken one stops keel.
A guard on `Edit` or `Write` also sees `MultiEdit` and `ApplyPatch`.

## What a hook is given

JSON on its standard input: `session_id`, `cwd`, `permission_mode`,
`hook_event_name`, `transcript_path`, `agent_id` and `agent_type` in a subagent,
and the event's own fields, such as `tool_name`, `tool_input`, `tool_use_id`,
`tool_response`, `prompt`, `source`, `reason`, `error` or
`last_assistant_message`. It runs with `/bin/sh -c` in the session's folder, with
`CLAUDE_PROJECT_DIR` and `KEEL_PROJECT_DIR` set, and without keel's credentials
(see [sandbox](sandbox.md)).

## What it says back

| Exit | Meaning |
| --- | --- |
| 0 | Go on. Output that is JSON is read as an answer |
| 2 | Refuse; stderr is the reason |
| other | It failed: a line to you, and nothing is blocked |

With `onFailure = "block"` a failing hook refuses (not at `Stop`). A JSON answer
may carry `continue`, `stopReason`, `systemMessage`, `decision`, `reason` and
`hookSpecificOutput` (`permissionDecision`, `updatedInput`, `additionalContext`,
`updatedToolOutput`). At `SessionStart`, `UserPromptSubmit` and `PreCompact`,
plain text on exit 0 is added to what the model reads.

Several hooks run at once; the strictest verdict wins.

At `StopFailure`, `Interrupt` and `SessionEnd` there is nothing left to hold
back: an answer is not read, and exit 2 is only a line to you.

## Entry keys

`type` (only `command` runs), `command`, `timeout` (seconds), `args` (run without
a shell), `if` (a permission rule, on tool events), `onFailure`, `async`.

Time limits without `timeout`: 30 s at `UserPromptSubmit` and `Interrupt`, 1.5 s
at `SessionEnd` (where a `timeout` counts up to 60 s), 600 s elsewhere. keel
waits for an `async` hook, and it cannot block.

`StopFailure` and `Interrupt` hooks run while you already have the prompt back.
Your next prompt, or the session's end, waits up to 5 s for them.

## Not yet

- `http`, `prompt` and `agent` hooks do not run.
- A hook shares keel's terminal.
- For `ApplyPatch`, `tool_input.file_path` is not there.
- A hook's `if` judges an MCP tool called through `CallTool` as a read.
- `StopFailure` has no `error_details` and `Interrupt` no `via`.
- keel's own limits end a turn as a `StopFailure` with `unknown`.
- A turn that a signal ends is an `Interrupt` from `user`.
- `SessionEnd` is never `clear`, `resume` or `logout`: nothing in keel does those.
