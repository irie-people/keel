# keel: what makes it better, in order

The owner, 2026-12-29: better for us than Claude Code; "max composable usable
with any provider, but lets first set it up for ourself using local irie";
"local first mentality"; ideas from Claude Code, T3 Code and Crush; and "keel is
independant of irie although used in irie".

## The goal

The owner, the same day: "my vision for keel in irie is the default harness to
take place of claude code, with matched functional parody with adjustments we
make like auto mode is default on, and i think i want to add agent db memorie
stuff to help swarm and hive mind kind of operations, on top of building into
the rust code iries skills for token effieciencies, handoffs, sub agent context
usage, all the things the whole 9 yards".

And: "keel will be free for all to use and be the new foundation irie is build
on, then irie ui can get less girthy and we have room to make efficiency
improvments in a plethera of areas as more options open to us".

So keel is the engine, free under MIT or Apache-2.0, whole without Irie; and a
host such as Irie is a view of it. What a host has to build round another
harness today (reading its screen for its state, its transcripts for a handoff,
a list of its costs) keel says itself, over one interface that any client can
use. In this order:

1. **Parity.** What we use in Claude Code, keel does. [PARITY.md](PARITY.md) is
   the list, and what is still missing from it.
2. **Our adjustments.** Auto mode is the default (built), rules and a sandbox in
   place of a model that judges each command (built), local first.
3. **What a host does today, built in:** handoffs, short compactions, recall, a
   budget for subagents, a line for the model (rounds 6 and 7).
4. **A hive:** a small shared record for agents that work together (round 8).
5. **The switch** (round 9), one kind of session at a time.

And through all of it, **beauty**. The owner, the same day: "i think making it
pretty should be a foundational aspect of keel". So it is part of done, in every
round, not a coat of paint after the last one:

- One look with Irie. Colours, spacing and rules come from
  [Roots](https://github.com/irie-people/roots), the design library Irie's clients
  draw from, in its palettes, light and dark. A colour lives in one theme file of
  keel's, never in the code that prints.
- Calm. Few colours, and red only where keel needs you or something failed.
  Colour never says a thing alone: a mark or a word says it too.
- What the agent says stands out; what it did is quieter; the details are one key
  away. Markdown, code and diffs are set as they are meant to be read.
- Nothing jumps, flickers or scrolls away under your eyes.
- Plain where it must be: whole with `NO_COLOR`, in 16 colours, at 60 columns, for
  a screen reader and in a pipe.
- Shown, not claimed. Every screen has a picture made from a fixed session, in
  light and dark, and a change to how keel looks comes with its pictures.

There is a date. Claude Code's auto mode asks a model before each command. On a
local model that check is a prompt of about 40,000 tokens on the same server, and
from 16 February 2027 Claude Code no longer sends it for models that are not
Claude ([its own page](https://code.claude.com/docs/en/auto-mode-classifier-billing.md)).
keel's auto mode asks no model at all. Local sessions should be on keel by then.

## Where it wins

Most of the owner's sessions run a local model through Claude Code, whose prompt
was made for another model. On one shared local server every prompt token is time
for every session, so a small harness wins twice. Keel's fixed prompt and tools
take about 3,800 tokens by its own count, a byte every three, instruction files
aside; tests keep them under 4,000.

`tools/harness_bench.py` gives both harnesses the same tasks on the same local
model. First pairs, 2026-12-29 (three easy tasks, one run each, on a busy
server, so a direction and not a result):

| task | Claude Code | keel |
|---|---|---|
| stock | pass, 48.7k tokens in | pass, 18.3k |
| contacts | pass, 78.9k | pass, 18.2k |
| durations | pass, 66.5k | pass, 24.6k |

The full run (13 tasks, five of them hard, twice) waits for a quiet server. The
gate from then on: no round ships that passes fewer tasks than Claude Code does
on the same model.

## Rules for every round

- Composable: a part is a trait in keel-core and a crate that fills it.
  keel-cli alone knows which are plugged in. Nothing in keel knows about Irie;
  Irie uses what any host could.
- Local first: the default model is a local one, nothing needs an account, and a
  feature that works only with one vendor's API is an extra.
- Never emulate a permission mode a model or host lacks; say it is missing.
- Ideas, not text: Crush's licence (FSL) forbids competing use of its code.
  T3 Code is MIT; name it in THIRD_PARTY.md if code is ever taken.

## Rounds

1. **Safe without asking** (built 2026-12-29). Permission rules, the sandbox,
   projects that can only tighten, one shared local model.
2. **At home in a host.** Hooks in Claude Code's dialect (PreToolUse, Stop,
   Notification and the rest), read from `--settings`, so a host such as Irie
   sees working, needs you and done, and can hold a call. Skills and custom
   agents, listed by name and loaded on demand. Then an Irie adapter for keel.
   From Claude Code.
3. **Drivable by anything.** `keel acp` on stdio, for Zed, T3 Code and other ACP
   clients. MCP both ways: a client for servers, and `keel mcp` that offers
   launch, wait and read to other agents. A stream that resumes from an event's
   sequence number; the log already has them. From T3 Code.
4. **Many hands.** The Task tool, subagents in worktrees, a model per role.
   Checkpoints per turn under hidden refs, rewind, and review to pull request.
   From T3 Code and Claude Code.
5. **A pleasure to use.** The real terminal UI. First its look, by the rules
   above: the theme from Roots, the pictures, then the prompt, tool lines, diffs
   and the permission question. Then a command palette, a model switch in
   mid-session that keeps the conversation, a notification when keel waits for an
   answer and its window is not in front, a permission prompt that does not cover
   what it is about. The last four from Crush. It starts as soon as the command
   line is wired, beside rounds 6 and 7, not after them.

6. **Nothing lost between contexts.** From Irie, measured there.
   - *A handoff note made without a model:* the user's messages word for word,
     open tasks, commands still running, files read and changed, where git
     stands. All of it is in the session log already.
   - *Short compactions.* The model writes only what the note cannot know:
     decisions and their reasons, what was tried, what comes next. In Irie's lab
     that took 7 to 12 s in place of 18 to 35, and lost no fact in ten rounds.
     Built, with the note above but for the running commands and git. The request
     for it only adds to the session's own, so a saved prompt is used again.
   - *Hand on:* a new session starts from the note, on any model or provider.
   - *Recall:* a tool that searches the logs of past sessions by words. At a 35B
     model's size, searching the other agents' records does about as well as a
     shared memory product. No agent we watched for two weeks used the search it
     had, so the tool's description says when to; and what it finds is a hint to
     check, never an order: one planted record broke a quarter of the steps.
   - *Memory files:* an index read at the start, one fact a file, with the
     session it came from. The list stays short, and keel writes to it: small
     models hardly ever do, and lists that only grow made agents worse.
7. **Every token counted, every slot shared.**
   - *A line for the model.* Keel processes on one server take turns, as many at
     once as it has slots. Without a line, 30 agents on a server with four slots
     timed out and began again: 97 of 109 requests failed one morning. A server
     that other programs use too needs the line in front of it, and keel's own
     then switches off (`at_once = 0`).
   - *Subagents on a budget:* a cap on turns and tokens, the cheapest model that
     does the job, a report of set length in place of a transcript, and what each
     one used shown to its parent. Never two on the same code at once (16% of
     jobs done, against 62% by one agent). What they share is named exactly before
     they start, and done means that a command passed.
   - *A ledger:* tokens read, reused and written, by turn, tool and session, and
     what the largest tool answers cost.
   - *Only ever added to.* A local server can go on from a saved prompt only when
     the new one continues where the old one ended; any change before that means
     reading all of it again. With room for saved prompts and nothing changed in
     the middle, one server computed 28% of the tokens it was sent, not 98%.
     So the prompt's start never changes in a session (built); a peer's news, a
     finding or a recalled memory comes as a new message at the end; and old tool
     output is cut only at a compaction. A test holds each request to be the one
     before it, continued.
   - Long outputs go to a file (built).
8. **A hive.** One SQLite file per project, a crate of its own (keel-hive), off
   until a session has company. Kept small, as the research says: no memory
   product was worth installing, and the gain is in knowing who does what.
   - *Tasks* with an owner and a claim that runs out by itself.
   - *Findings,* append-only: a line, its evidence (a file, a commit, a test) and
     who wrote it, which keel fills in and an agent cannot.
   - *Checked or only said.* A finding counts as checked when a test or another
     agent says so, can be contested, and is shown with its standing. One false
     entry that nobody contests is otherwise repeated almost every time.
   - *Little of it in the prompt:* what my peers are doing and what is new, a few
     lines; the rest by search, and all of it by search in a large group, where a
     board everybody reads costs more than it gives. Never the user's word: a
     peer's note is marked as a peer's.
   - No locks that an agent holds: they stall the rest.
   - The proof it needs: the same twenty or so jobs with it, without it, and with
     plain recall in its place, counted by finished work, then time and tokens.
     Published trials put a plain search level with shared memory, so recall comes
     first. If the hive does not win, it stays off.
9. **The switch.** A kind of session moves to keel when its rows in PARITY.md are
   done, keel passes no fewer tasks than Claude Code on the same model
   (`tools/harness_bench.py`), and a week of real use lost no work. First helpers
   on a local model, then every local session, then the rest. Claude Code stays
   installed, one setting away. Sessions on a Claude model need an API key in
   keel, paid by use: a Claude subscription only works in Claude's own apps.

10. **A thinner host.** Once keel says a thing itself, Irie's own code for it can
    go, for keel sessions first and for good when nothing else needs it: state
    read from a terminal, handoff notes, compaction, recall, the ledger, the line
    for the model. Each removal shows the lines and the work it saved. keel gains
    nothing that only Irie can use: the interface is ACP and keel's own event
    stream, and a second client proves it.

## Local models first

Crush's tracker shows where harnesses fail on local models, so these come before
round 5. Its code and prompts stay out (FSL); these are ideas.

1. **A tool call written as text** (built 2026-12-29; Crush issue 2073). Some
   local models answer with the call's JSON or tags in place of a call. A reply
   that is nothing but calls to tools on offer becomes those calls and goes
   through the same gate as any other; prose around one leaves it text, so a
   quoted file never runs. `TextCalls` in keel-openai wraps any provider.
2. **Never past the window** (issue 824: prompts that overflow, fail and loop).
   Two compactions a turn is the cap today; prove it with a small window.
3. **Discovery.** Ollama's models, their abilities and loaded context are found
   already; do the same for LM Studio and llama.cpp servers.
4. **Language servers as tools.** Definition, references and diagnostics, so a
   small model looks up what it would guess, and hears at once when an edit does
   not compile. A new crate, keel-lsp.
5. **Tools from any command.** A few lines of config make a program a tool, with
   its own permission for each action; no rebuild.

Later, from the same report: one background server that several clients share, a
limit on how much old tool output a session keeps (issue 4246: 4.8 GB in five
months), usage by project.

## Known gaps

- "Always" at a prompt allows the whole tool for the session; it should allow
  the command that was asked about.
- A project's machine-local Claude Code settings file is not read.
- A rule that closes a folder by its full path, inside the project, can be got
  round by a command that renames the folder above it. Bare names (`secrets`,
  `.env`) and anything outside the project cannot.
- `ps`, `git init` and `git config` do not run in the sandbox (setuid, and a
  config that can name programs to run); they need `unsandboxed`.
- The sandbox is macOS only. Elsewhere every command asks.
- A vague task sends a local model searching: one session made 38 calls before
  it asked what was meant. The loop should notice and ask sooner.
