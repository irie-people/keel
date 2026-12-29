# Tools

These are what the model can do, and when keel stops to ask you.

## Try it

```toml
# ~/.config/keel/config.toml
[tools]
extra = ["MultiEdit", "ApplyPatch"]
```

```sh
keel "find where the config is read and explain it"
```

## The built-in tools

"Writes ask" below means: asks in `default`; runs in `acceptEdits` and `auto`
inside the project. "Commands ask" means: asks unless a rule allows it, it only
reads, or it is sandboxed in `acceptEdits` or `auto`. `plan` refuses both.

| Tool | What it does | When it asks |
| --- | --- | --- |
| `Read` | Reads a file or image | Never, unless a rule says |
| `Write` | Creates or replaces a file | Writes ask |
| `Edit` | Replaces text in a file | Writes ask |
| `MultiEdit` | Several edits to one file (extra) | Writes ask |
| `ApplyPatch` | Applies a patch (extra) | Writes ask |
| `Glob` | Finds files by name | Never, unless a rule says |
| `Grep` | Searches file contents | Never, unless a rule says |
| `LS` | Lists a folder | Never, unless a rule says |
| `Bash` | Runs a shell command | Commands ask |
| `BashOutput` | Reads or stops a background command | Never |
| `WebFetch` | Fetches a web page | Asks in all but `bypassPermissions` |
| `TodoWrite` | Keeps a task list | Never |
| `Recall` | Searches earlier sessions of this project | Never |
| `Skill` | Loads a skill | Never, unless a rule says |
| `Task` | Hands work to a subagent | Never; the child's calls ask |
| `FindTool`, `CallTool` | Find and call MCP tools | As the tool it names |

`WebFetch` also asks in `auto`, unless a rule allows it; `plan` refuses it.
`Skill` exists only when a skill may be used by the model; `FindTool` and
`CallTool` only when some MCP tool is not listed up front.

## Limits worth knowing

- `Read` gives up to 2000 lines and shows PNG, JPEG, GIF and WebP images.
  Other binary files are refused.
- `Write` and `Edit` need the file read first, and unchanged since.
- `Glob` returns up to 100 files, newest first, and follows `.gitignore`.
- `Grep` can list files, lines or counts, with context lines and file types.
- `Bash` stops a command after 120 s, or up to 600 s if the call asks.
- Output past 30,000 bytes or 2,000 lines keeps its head and tail; the whole of
  it is saved under keel's `spill/` folder.
- A background command (`run_in_background`) has no timeout. At most 8 run at
  once, and they end with the session. `/status` lists the running ones.

## WebFetch

It gets `http` and `https` only: HTML, text, JSON or XML, up to 5,000,000 bytes,
5 redirects and 30 seconds. It refuses URLs with a password, and addresses that
are private, loopback, link-local or reserved.

## Recall

`Recall` searches the kept sessions of this project, or of all projects if asked,
and returns up to 8 matches. What it finds is a record, and may be wrong.

## Not yet

- There is no web search tool.
- `WebFetch` cannot use a proxy or reach your own machine.
- A guard stops the same call repeated, but not two calls taking turns.
