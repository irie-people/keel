# Sessions

Every conversation is kept, so you can return to it, copy it or search it.

## Try it

```sh
keel sessions              # newest first
keel sessions parser bug   # those that say these words
keel --continue            # the newest one started here
keel --resume 4f2a9c1b
```

The id above is an example; use one from `keel sessions`.

## Return and copy

| Flag | Meaning |
| --- | --- |
| `-c`, `--continue` | Resume the newest session of this folder |
| `--resume ID` | Resume by id, or a unique start or end of one |
| `--fork ID` | Copy a session and go on in the copy |

`--resume` cannot be combined with `--continue` or `--fork`, nor `-c` with
`--fork`. A resumed session works in the folder it was made in, whatever folder
you are in. It keeps its model unless you name another.

One keel may write to a session at a time. A second is told which process has it,
and offered `--fork`.

## The list

`keel sessions` shows the short id, age, model, folder and title. With words, it
shows up to 20 matching sessions with a line of each.

## Where they live

One log per session under `sessions/` in keel's data folder. A log is only added
to: a rewind or compaction leaves the earlier lines in the file.

## Compaction

When the conversation fills 75% of the model's window, keel replaces it with a
note and a summary. Change the point with `compact_at` under `[context]`.
`/compact` does it now; `/compact NOTE` says what to keep. A `PreCompact` hook can
refuse.

## Recall

The model has a `Recall` tool that searches earlier sessions; see
[tools](tools.md).

## Not yet

- Forking a session that is open reads its log while it is being written.
- A fork that fails leaves a copy behind.
- Resuming with another model is not recorded in the session.
- There is no command to delete a session.
