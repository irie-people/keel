# Skills and commands

Teach keel your own procedures, and give repeated prompts a short name.

## Try it

```sh
mkdir -p ~/.config/keel/commands
printf 'Review the diff for $ARGUMENTS\n' > ~/.config/keel/commands/review.md
keel
# then type: /review src/parser.rs
```

## Where they live

keel reads these folders, later ones winning a name:

1. your keel config folder, `~/.config/keel`
2. each folder in `extensions.dirs`, in order
3. the project's nearest `.keel` folder, if you trust it

Inside each:

| Path | What it is |
| --- | --- |
| `skills/<name>/SKILL.md` | A skill, with any files beside it |
| `commands/**/*.md` | A command; `git/commit.md` is `/git:commit` |
| `agents/*.md` | An agent; see [agents](agents.md) |

Claude Code's `.claude` folders are **not** read for skills, commands or agents
unless you list them:

```toml
[extensions]
dirs = ["~/.claude", "/home/alice/work/app/.claude"]
```

A relative entry is a folder of the project and needs the project trusted.

## Front matter

A file may start with `---` YAML. keel reads:

| Key | Used by | Meaning |
| --- | --- | --- |
| `name` | skills, agents | Name, else the folder or file name |
| `description` | all | Shown in lists |
| `argument-hint` | commands | Shown in `/help` |
| `disable-model-invocation` | skills | The model may not load it |
| `user-invocable` | skills | `false` hides it from you |

Without a `description`, a skill or command shows its first line. Booleans may be
written `true`, `yes`, `on`, `1` or their opposites. A skill whose front matter
cannot be read is not offered to the model. Files over 256 KiB, or that lead out
of their folder, are left out.

## Arguments

In a command, `$ARGUMENTS` is everything after the name, and `$0`, `$1` or
`$ARGUMENTS[0]` are single words. `\$` is a plain dollar. Arguments the file
never used are added on a last line. keel does not run shell commands (`!cmd`)
or include files (`@file`) from a command.

## Skills and the model

The model sees a short list of skill names (up to `extensions.listing_tokens`,
default 250 tokens) and loads one with the `Skill` tool, which also searches the
rest. A skill that a `deny` rule on `Read` covers is hidden. `/skills` lists
skills and commands; `/help` shows up to 12 of them.

## Instruction files

These are read into the system prompt, each up to 40,000 characters:
`~/.claude/CLAUDE.md`, then `KEEL.md` in your keel config folder, then
`CLAUDE.md`, `AGENTS.md` and `CLAUDE.local.md` in each folder from the
filesystem root down to where you are. A line's `@path` imports that file, five
levels deep, except inside code.

## Not yet

- A command cannot run a shell command or include another file.
- Skills, commands and agents in `.claude` need `extensions.dirs`.
- A `KEEL.md` in a project folder is not read, only the one in your config folder.
- A built-in command wins over yours of the same name, and a name with a space
  cannot be run.
- A single word starting `/`, such as `/tmp`, is taken as an unknown command.
