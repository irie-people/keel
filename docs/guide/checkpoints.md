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

Before the first call of a turn that may change files, keel copies the project's
files: all but those its `.gitignore` files and `.git/info/exclude` ignore. keel
lists the files itself and hands git only what to store. Copies go in a git
repository of keel's own, under `checkpoints/` in keel's data folder, and no git
that keel starts is told where your project is. Your `.git`, index, branches and
stash are not touched. It needs a `git` program on your `PATH`.

| Key under `[checkpoints]` | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Copy before changes |
| `max_files` | 20000 | More files than this: no checkpoint |
| `max_file_mb` | 5 | Larger files are left out |
| `max_total_mb` | 1024 | Bigger in total: no checkpoint |

`--no-checkpoints` turns it off for one run. Subagents take none.

## What is left out

A checkpoint holds none of these, and a rewind leaves them as they are:

- what the project ignores, even a file git tracks;
- a repository inside the project, a submodule, and any folder that holds a
  `.git`;
- folders named `.git`, `.hg`, `.svn`, `.jj`, `.bzr`, `_darcs` or `.pijul`;
- a folder or file keel cannot read, and a folder more than 200 folders down;
- pipes, sockets and devices;
- a file larger than `max_file_mb`.

## When no copy is made

keel says once in a session that a rewind will not bring the files back, and
carries on. The reason is in keel's log. It looks again by itself:

| Why | It looks again |
| --- | --- |
| More than `max_files` files | At the next turn |
| Over 10,000 folders and files that can only be left out | At the next turn |
| The ignore rules cannot be read, the system failed, or no `git` | At the next turn |
| More than `max_total_mb` in all | After ten minutes, or after a rewind |
| Listing the files took over a minute | After ten minutes, or after a rewind |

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

`--undo` takes the id that keel printed after a rewind. A rewind only overwrites
or removes a file when the copy made just before holds it as it is, so every
rewind can be taken back.

What a rewind left it names, on two lines at the most: the files it could not
take back, and the folders its checkpoint has no copy of, such as a repository
inside the project. Those folders are named at every rewind, changed or not.

## Not yet

- Copies are never cleared away; delete the folder when you like.
- Not brought back: permission-only changes, empty folders, setuid bits, and
  hard links (two files come back).
- Your global gitignore is not read, so what only it ignores is copied.
- keel reads `.gitignore` itself, and in rare cases not as git does: a rule line
  that is not UTF-8 matches nothing, and a folder whose `.gitignore` is over
  1 MiB is left out.
- Why no copy was made is in the log, not on the screen.
- With checkpoints off, `rewind` of the files fails.
- `--undo` puts back files only and takes no session lock.
- `keel rewind` runs no hooks and starts no MCP servers.
- Tested on macOS only, with git 2.54 and 2.56.
