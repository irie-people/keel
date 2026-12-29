# Checkpoints

keel copies your files before a turn changes them, so you can go back.

## Try it

```sh
keel                  # ask for a change, then type:
                      #   /rewind        list the prompts
                      #   /rewind 1      back to before the newest one
keel rewind           # the same from outside a session
keel rewind 1
```

## What is kept

Before the first call of a turn that may change files, keel copies the project,
following its `.gitignore`. Copies go in a git repository of keel's own, under
`checkpoints/` in keel's data folder. Your `.git`, index, branches and stash are
not touched.

| Key under `[checkpoints]` | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Copy before changes |
| `max_files` | 20000 | More files than this: no checkpoint |
| `max_file_mb` | 5 | Larger files are left out |
| `max_total_mb` | 1024 | Bigger in total: no checkpoint |

`--no-checkpoints` turns it off for one run. Subagents take none. If a copy
cannot be made, keel says so once and carries on.

## Going back

Prompts are numbered from 1, newest first. `(talk only)` marks one with no copy.

| Command | What it does |
| --- | --- |
| `/rewind` | List the prompts |
| `/rewind N` | Back to before prompt N, files too |
| `/rewind N talk` | The conversation only |
| `/rewind undo` | Put the files back as before the last rewind |
| `keel rewind` | List the newest session's prompts |
| `keel rewind N` | Go back |
| `keel rewind N --keep-files` | Leave the files |
| `keel rewind --session ID` | Choose the session |
| `keel rewind --undo CHECKPOINT` | Put the files back |

`--undo` takes the id that keel printed after a rewind. A rewind only overwrites a
file when the copy made just before holds it, and names what it left.

## Not yet

- Copies are never cleared away; delete the folder when you like.
- Not brought back: files your `.gitignore` covers (even ones git tracks),
  permission-only changes, empty folders, setuid bits, and hard links (two files
  come back).
- Your global gitignore is not read.
- Listing that takes over a minute gives up, and tries again after ten.
- With checkpoints off, `rewind` of the files fails.
- `--undo` puts back files only and takes no session lock.
- `keel rewind` runs no hooks and starts no MCP servers.
- Tested on macOS only.
