# Agents

Hand a piece of work to a subagent with a fresh context, and get its report back.

## Try it

```sh
mkdir -p ~/.config/keel/agents
cat > ~/.config/keel/agents/reviewer.md <<'END'
---
name: reviewer
description: Reviews a diff and lists real problems.
tools: Read, Grep, Glob
---
Review what you are given. Report only problems you can show in a line.
END
keel agents
keel --agent reviewer -p "review the last commit's files"
```

## The Task tool

The model calls `Task` with:

| Input | Meaning |
| --- | --- |
| `prompt` | What to do; the child sees nothing else |
| `agent` | Which agent; `general` if not named |
| `isolation` | `"worktree"` for a git copy of its own |

The child runs to the end of one turn and reports back: its answer (cut to
`subagents.report_chars`), its cost and, with a worktree, where it is.

## Built-in agents

| Agent | Tools | For |
| --- | --- | --- |
| `general` | All the parent's | A self-contained task |
| `explore` | `Read`, `Grep`, `Glob`, `LS` | Looking things up, changing nothing |

A file of the same name replaces a built-in.

## Agent files

Files live in `agents/*.md` in the folders that [skills and
commands](skills-and-commands.md) lists. The body is the agent's instructions.

| Key | Meaning |
| --- | --- |
| `name` | Else the file name |
| `description` | Shown to the model and in `keel agents` |
| `tools` | Only these tools; `mcp__server` means all of a server's |
| `disallowedTools` | Never these |
| `model` | Use this model; `inherit` means the parent's |
| `maxTurns` | Cap on model calls |

A file whose keys cannot be read is left out, with a note. A child never gets a
tool its parent lacks.

## A copy of the project

With `isolation: "worktree"`, the child works in a git worktree made from your
present commit, under keel's `worktrees/` folder. Its edits to your project, to
the shared git folder and to other copies are refused in every mode. If it did
nothing there, keel removes it; else it keeps it and tells the parent how to look
at it. Nothing is merged for you. It needs a git repository with a commit.

In the sandbox, its commands may commit in the copy and nothing more: of the
shared git folder they write only git's objects and the copy's own part. Your
branches, stash, `HEAD`, index, hooks and git config stay as they are, so a kept
copy's commits are on its own detached `HEAD`, on no branch.

## The same rules and mode

A child runs under your rules and mode, and its questions come to you.

## Limits

| Key under `[subagents]` | Default | Meaning |
| --- | --- | --- |
| `max_parallel` | 0 | At once; 0 means 1 for a local model, else 4 |
| `max_depth` | 1 | Subagents may not start their own |
| `max_turns` | 50 | Model calls per child |
| `report_chars` | 4000 | Most characters of an answer kept |
| `model` | unset | Model for children that name none |

If a child's model cannot be reached, it runs on the parent's, with a note.
`--agent NAME` runs your own session as that agent; `/agents` lists them.

## Not yet

- keel never clears worktrees it kept; remove them yourself.
- A worktree has no uncommitted changes, submodule contents or LFS files.
- Without the sandbox, a child with a worktree can still move branches of your
  repository, once you allow the command.
- A `tools` entry with a rule, such as `Bash(git log:*)`, keeps all of `Bash`.
- An agent that has `CallTool` can reach every MCP tool.
