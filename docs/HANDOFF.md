# keel: handoff from the lead session (2026-12-09)

> Updated 2026-12-13 by the audit (docs/AUDIT-2026-12-13.md): names changed from
> tern to keel throughout; §3 says what compiles and what is still planned.

The owner asked: "make our own custom harness that's better than Claude Code and
T3 and the rest; spawn a dozen agent swarm for implementation". Then: "fork this
and give it to Enki". This file is everything the lead session decided and did,
so the work can carry on without reading the earlier conversation.

## 1. What keel is

A coding-agent harness (the agent loop itself, like Claude Code or Codex CLI,
not a control plane like T3 Code), written in **Rust** (the owner's rule since
2026-11-09: everything new is Rust; see the `rust-stack` skill). Binary: `keel`.
The name was `tern` (a pun on agent turns and the Arctic tern's long
migration) until 2026-12-09, when the owner chose **keel**: the part of a boat
that keeps it upright and on course, as the harness keeps an agent. The rename
was finished in the audit of 2026-12-13 (docs/AUDIT-2026-12-13.md).

Why it beats Claude Code, T3 Code, OpenCode, Codex and the rest:

1. **Any model, first class.** Native Anthropic Messages API (prompt caching,
   adaptive thinking, effort, refusal fallbacks) plus OpenAI-compatible chat
   completions and Ollama's native API (local models: Ollama, llama-server,
   LM Studio, vLLM, free hosted ones). A model per role (lead, workers,
   compaction, titles). T3 says "No" to local models; Claude Code is Claude-only.
2. **Native swarm.** A `Task` tool that runs subagents in parallel, each
   optionally in its own git worktree, with budgets, depth caps and a shared
   board; `keel swarm "goal" -n 12` runs a lead that plans, fans out and merges.
3. **Outlives everything.** Event-sourced, append-only session log with sequence
   numbers: resume after a crash, fork at any event, rewind files and
   conversation together (per-turn git snapshots under hidden refs).
4. **Cache-perfect context.** Append-only transcript (required by Anthropic's
   preserved thinking), byte-stable prefix (tools, then system, then messages),
   reminders as mid-conversation system messages, a cache-hit meter, and
   compaction that rarely blocks (background summary at 60% of the window,
   block only past 75%, after the Macro patterns in the `agent-runtime-patterns` skill).
5. **Fast and lean.** One static Rust binary, instant start, little memory.
6. **Claude Code compatible.** Reads CLAUDE.md / AGENTS.md, `.claude/skills`,
   `.claude/commands`, `.claude/agents`, settings.json permissions and hooks,
   `.mcp.json`. The owner's 200+ skills work on day one. Tools use Claude
   Code's names and argument shapes (`Read`, `Write`, `Edit`, `MultiEdit`,
   `Glob`, `Grep`, `LS`, `Bash`, `BashOutput`, `KillShell`, `WebFetch`,
   `TodoWrite`, `Task`, `Skill`, plus `ApplyPatch` for GPT-style models, and
   `mcp__server__tool`), so existing permission rules and hook matchers work
   unchanged and Claude models get the tool shapes they know best.
   **Write every description and prompt ourselves**: never copy text from
   `~/Workspaces/Harness/system_prompts_leaks` or any leaked prompt.
7. **Safe by default.** Permission rules in Claude Code syntax, modes (default,
   acceptEdits, plan, bypassPermissions), macOS Seatbelt sandbox for Bash,
   dangerous-command detection, money caps enforced in code.
8. **Interop.** MCP client (stdio + streamable HTTP) and an ACP agent server
   (`keel acp`), so Zed, T3 Code and any ACP client can drive keel. Irie runs
   it as a generic-harness profile.
9. **No telemetry, local first.** Nothing leaves the machine but model calls.
10. **Proof.** An eval runner (wave 2) that runs keel and other harnesses on the
    same tasks and reports pass rate, cost and time.

Never use the owner's Claude subscription (Claude Code's OAuth) from keel; that
breaks Anthropic's terms. Credentials: `ANTHROPIC_API_KEY`, else
`ANTHROPIC_AUTH_TOKEN`, else `ant auth print-credentials --access-token`
(after `ant auth login`, which the owner has not run yet: `ant auth status`
shows no credential on 2026-12-09). Local models need nothing.

## 2. Where things are

- Repo: `~/Workspaces/Harness/keel` (git init'd, **no commits yet**).
- Workspace `Cargo.toml`: done. Every external crate is declared in
  `[workspace.dependencies]`, pinned with `=` to its newest release that was at
  least two weeks old on 2026-12-09. Edition 2024, rust-version 1.89, resolver 3.
- `crates/keel-*/`: one directory per crate (see §4). Only `keel-core` has files.
- `tools/dep_age.py`: the script that picked the versions (crates.io
  `/versions?sort=date` endpoint, generic User-Agent). Temporary dev glue.
  Use the paginated endpoint: `/api/v1/crates/<name>` returns a truncated
  version list (it offered toml 0.9.8 when 1.2.3 qualified).
- `tools/dep_versions.json`: its output for 59 crates (version, date,
  licence, repository, description): the source for `THIRD_PARTY.md`.
  Some listed crates are not in the workspace (two-face, html2text, rmcp,
  nucleo-matcher, which, memchr, bstr, indexmap, encoding_rs,
  agent-client-protocol): checked, not chosen.
- Toolchain: `export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"`
  (cargo 1.100.1, rustc 1.100.1). Machine: M5 Max, 18 cores, 128 GB.

## 3. keel-core: done and still to write

Done (since the audit of 2026-12-13 it compiles, clippy is clean with
`-D warnings` and its 19 tests pass):

- `Cargo.toml` (feature `testing` exposes test doubles to other crates).
- `src/lib.rs`: the modules that exist and their re-exports; the planned ones
  are named in its doc comment. Add each module and its re-exports as you
  write it.
- `src/ids.rs`: `SessionId` (UUID v7 string, `short()` = last 8 chars;
  `parse`, `FromStr` and serde refuse anything but 1 to 64 ASCII letters,
  digits, `-` and `_`, since ids name files in the store), `InvalidId`,
  `CheckpointId`, `type Seq = u64`.
- `src/message.rs`: `Role {User, Assistant, System}`, `Message`,
  `ContentBlock {Text, Image, Thinking{thinking, signature}, RedactedThinking,
  ToolUse, ToolResult, Opaque{provider, raw}}`, `ToolResultContent`,
  `ImageSource`, helpers.
- `src/money.rs`: `Usd` (i64 micro-dollars, never floats; serde as a 6-decimal
  string, accepts numbers in config), `Pricing` (per MTok;
  `per_mtok(input, output, cache_read)` takes the cache-read price, a
  twentieth of input on Opus 5.5 and Sonnet 5.5 but a fortieth on Fable 5.2,
  and puts 5-minute cache writes at 1.25x input; `Pricing::new` sets all four)
  with `cost(&Usage)`.
- `src/provider.rs`: `ToolSpec` (here until `tool.rs` exists; move it there
  and keep the re-export), `Effort`, `ThinkingMode`, `ThinkingDisplay`,
  `Speed`, `RequestPurpose`, `SystemBlock`, `CacheHints`, `ModelRequest`,
  `Usage` (saturating sums),
  `StopReason`, `ModelResponse`, `StreamEvent` (ends with exactly one
  `Completed(ModelResponse)` carrying the assembled message), `ResponseStream`,
  `ProviderError` (classified, `is_retryable`), `ModelInfo`, the `Provider`
  trait, `complete()`, `ModelRef`, `default_aliases()`, `ProviderRegistry`
  (`resolve("opus" | "provider/model" | "bare-model")`).

Written on 2026-12-14 (commit dc5740c, frozen since: every crate below
compiles against it) with these shapes, which the lead planned before the
swarm started. The code is the reference where it differs from a line here;
`hooks.rs`, `subagent.rs` and `host.rs` are still to write, with keel-policy,
keel-swarm and keel-mcp:

- `tool.rs`: `ToolSpec {name, description, input_schema}` (written, in
  provider.rs for now; move it here); `trait Tool { fn
  name(&self) -> &str; fn spec(&self) -> ToolSpec; fn is_read_only(&self,
  input) -> bool { false }; fn permission(&self, input, ctx) ->
  PermissionRequest; async fn call(&self, input: Value, ctx: ToolContext) ->
  Result<ToolOutput, ToolError> }`; `ToolContext {session_id, call_id, cwd,
  project_root, additional_dirs, mode, cancel, progress: ProgressSink, files:
  Arc<dyn FileTracker>, checkpoints: Arc<dyn Checkpointer>, limits:
  ToolLimits, sandbox: SandboxPolicy, env, data_dir}`; `ToolOutput {content:
  Vec<ToolResultContent>, is_error, display: Option<ToolDisplay>}`;
  `ToolDisplay {Diff{path,before,after}, Command{..}, FileList, Todo, Text}`;
  `ToolError {InvalidInput, NotFound, PermissionDenied, Timeout, Cancelled, Io,
  Failed}`; `ToolLimits` (30 KB output, 2000 lines, 2000 chars a line, 120 s
  default and 600 s max timeout); `SandboxPolicy {enabled, allow_network,
  writable, denied_read}`; `ProgressSink` (wraps `Arc<dyn Fn(&str)>`);
  `trait FileTracker` + `InMemoryFileTracker` (read-before-edit and
  "changed since you read it" checks: mtime_ns, len, hash, partial);
  `trait Checkpointer {before_write(path), snapshot(label) ->
  Option<CheckpointId>, restore(id), list()}` + `NoopCheckpointer`;
  `TodoItem {content, status, activeForm}`; `ToolRegistry` (BTreeMap by name,
  so tool order is deterministic for the prompt cache).
- `event.rs`: `Event {seq, ts: jiff::Timestamp, kind: EventKind}`. Persisted
  kinds: SessionStarted{meta}, UserMessage{message, origin}, SystemNote{text,
  kind}, AssistantMessage{response}, ToolResults{message} (one user message
  with every result of the previous assistant message), ToolStarted,
  ToolFinished{call_id, is_error, duration_ms, display}, PermissionAsked,
  PermissionAnswered, Compacted{compaction}, CheckpointCreated, Rewound,
  TurnStarted, TurnEnded{reason, usage, cost}, ModelChanged, ModeChanged,
  SubagentStarted, SubagentFinished, Error{message, fatal}, Title.
  Ephemeral kinds (never persisted; carry the last persisted seq):
  TextDelta, ThinkingDelta, ToolInputDelta, ToolProgress, Status (live status
  line). `EventKind::is_ephemeral()`.
- `permission.rs`: `PermissionMode {Default, AcceptEdits, Plan,
  BypassPermissions}`; `PermissionRequest {tool, specifier, description, kind:
  AccessKind {Read, Write, Execute, Network, Other}, paths}`; `Decision {Allow,
  Deny{reason}, Ask}`; `trait PermissionPolicy {evaluate(req, mode) ->
  Decision; is_read_only(req) -> bool; add_rule(rule, scope)}`;
  `PermissionRule {effect: Allow|Deny|Ask, pattern}` in Claude Code syntax
  (`Bash(git status:*)`, `Edit(src/**)`, `WebFetch(domain:x.com)`,
  `mcp__github`); `RuleScope {Session, Project, User}`; `trait Approver`;
  `Approval {AllowOnce, AllowAlways{rule, scope}, Deny{feedback}}`.
- `hooks.rs`: `HookEventName` (PreToolUse, PostToolUse, UserPromptSubmit,
  Stop, SubagentStop, PreCompact, SessionStart, SessionEnd, Notification;
  serde names exactly as Claude Code's); `HooksConfig = BTreeMap<HookEventName,
  Vec<HookMatcher {matcher, hooks: Vec<HookCommand {type, command,
  timeout}>}>>` (settings.json shape); `HookInput {event, session_id,
  transcript_path, cwd, payload}`; `HookResult {decision: None|Allow|Deny|Ask|
  Block, reason, additional_context, system_message, updated_input, stop}`;
  `trait HookRunner {run(input) -> HookResult; has_hooks(event)}` + `NoopHooks`.
- `store.rs`: `SessionMeta {id, parent: Option<(SessionId, Seq)>, cwd,
  project_root, model, created_at, title, keel_version, agent_type,
  git_branch}`; `trait SessionStore {create, append(id, &[Event]), load,
  load_after(id, seq), list(filter), fork(id, at) -> SessionId, set_title,
  delete, transcript_path}`; `SessionFilter`, `SessionSummary`, `StoreError`.
- `context.rs`: `Transcript {messages, last_seq, epoch, estimated_tokens,
  last_input_tokens}`; `RequestTemplate`; `ContextBudget {used, window,
  fraction, advice: None|Background|Now}`; `Compaction {summary, through_seq,
  kept_messages, tokens_before, tokens_after}`; `trait ContextEngine
  {project(events) -> Transcript; apply(&mut t, event); build_request(t,
  template) -> ModelRequest; budget(t, model_info) -> ContextBudget; async
  compact(t, provider, model, instructions, cancel) -> Compaction;
  fit_tool_output(call_id, output, limits, spill_dir) -> ToolOutput}`.
- `subagent.rs`: `SubagentSpec {description, prompt, agent_type, model, tools,
  isolation: Shared|Worktree, cwd, parent, depth, max_turns, budget,
  background}`; `SubagentOutcome {session_id, summary, is_error, usage, cost,
  turns, worktree: Option<WorktreeInfo>}`; `trait AgentSpawner`;
  `SpawnerHandle` (an `Arc<OnceLock<Arc<dyn AgentSpawner>>>`, set late by the
  composition root to break the Task-tool/spawner cycle).
- `host.rs`: `trait SessionHost {session_id, subscribe() ->
  broadcast::Receiver<Event>, history(), submit(UserInput) (starts a turn, or
  steers a running one at the next tool boundary), interrupt(),
  answer_permission(call_id, Approval), set_mode, set_model, compact(instr),
  rewind(seq), status() -> HostStatus}`; `trait HostFactory {create(NewSession),
  load(id)}`; `UserInput {text, images, origin}`; `HostError`.
- `ext.rs`: `InstructionSource {path, scope, content}`, `SkillInfo`,
  `CommandInfo`, `AgentDef {name, description, tools, model, system_prompt}`,
  `ImportedSettings {permissions, hooks, env, mcp_servers, additional_dirs,
  default_mode}`, `ExtensionSet`, `expand_command(template, args)`
  ($ARGUMENTS, $1..).
- `config.rs`: `KeelConfig {model, small_model, subagent_model, effort,
  providers: BTreeMap<String, ProviderConfig {kind: Anthropic|OpenAiCompat|
  Ollama, base_url, api_key_env, headers, models, context_window}>, aliases,
  permissions, sandbox, hooks, mcp_servers: BTreeMap<String, McpServerConfig
  {Stdio{command,args,env,cwd} | Http{url,headers}}>, budgets, context
  {compact_at 0.60, block_at 0.75, ...}, claude_compat (default true), ui,
  swarm {max_parallel, max_depth, worktree_root}}`. Files:
  `~/.config/keel/config.toml`, then `<project>/.keel/config.toml`, then flags.
  `KEEL_HOME` overrides config and data dirs (tests set it).
- `util.rs`: `estimate_tokens` (bytes / 3; 1,600 an image), `truncate_middle`,
  `expand_tilde`, `keel_config_dir()` (`~/.config/keel`), `keel_data_dir()`
  (`~/.local/share/keel`).
- `testing.rs` (feature `testing`): `ScriptedProvider` is written (a queue of
  `Result<ModelResponse, ProviderError>`, `push_text`, `push_error`, records
  every request, an empty queue is an error rather than a hang, and
  `stream_events()` turns a response into the events a real provider sends).
  Still to write: `MemoryStore`, `StaticPolicy`, `AutoApprover`, `NoopHooks`,
  a passthrough `ContextEngine`, `ScriptedSpawner`, `test_tool_context(dir)`.
  Nothing in this module may sleep, poll or touch the network.

Done by the audit of 2026-12-13 (docs/AUDIT-2026-12-13.md): each member's
`Cargo.toml` with the workspace dependencies its §4 row needs, a one-line
`lib.rs` (`main.rs` for keel-cli); `cargo generate-lockfile`; every
`[[package]]` in Cargo.lock checked for the two-week rule with
`tools/lock_age.py` and the young ones pinned with
`cargo update -p name@ver --precise older` (pin-project-lite 0.2.19 stays, the
known exception: all older 0.2.x are yanked; the audit's Dependencies section
lists each pin); the whole workspace built, clippy-clean and tested once, so
the target dir is warm; `AGENTS.md` (+ `CLAUDE.md` pointing to it),
`THIRD_PARTY.md` (name, version, date, licence, source and use of each direct
crate), `README.md`.

Still to do: `docs/DESIGN.md`.

## 4. Crates and the 12 agents

| # | Crate | Owner's job | Public surface the composition root will call |
|---|---|---|---|
| 1 | keel-anthropic | Anthropic Messages API over reqwest + SSE: auth chain (above), prompt-cache breakpoints, adaptive thinking + effort per model, `fallbacks: "default"` with beta `server-side-fallback-2026-07-01`, `eager_input_streaming` on tools with tolerant-then-validated input parsing, refusal handling, Role::System as mid-conversation system messages, retries with backoff, model catalog + pricing, count_tokens. Tests against a fake SSE server (axum on 127.0.0.1:0) | `AnthropicProvider::new(name, &ProviderConfig) -> Result<Self, ProviderError>` |
| 2 | keel-openai | OpenAI-compatible chat completions (streaming, tool calls with argument deltas, `reasoning_content`, usage) and Ollama native `/api/chat` (`options.num_ctx`), model discovery (`/v1/models`, `/api/tags`, `/api/show`), conversions (tool results to `role: tool`, system notes, dropping foreign thinking/opaque blocks) | `OpenAiProvider::new(name, &ProviderConfig)`, `OllamaProvider::new(name, &ProviderConfig)` |
| 3 | keel-tools | Read (line numbers, offset/limit, images, binary detection), Write, Edit (exact unique match, replace_all, careful whitespace-tolerant fallback with clear errors), MultiEdit, ApplyPatch (Codex patch format), Glob (ignore + globset, newest first), Grep (ripgrep crates: modes, context, globs, types, multiline, head_limit), LS; read-before-edit and stale-file checks; checkpointer call before every write; proptest laws for edit and patch | `register_all(&mut ToolRegistry)` and each tool struct |
| 4 | keel-exec | Bash (fresh shell per call with cwd/env carried over, timeouts, process-group kill on cancel, head+tail truncation with spill to file, `run_in_background`), BashOutput, KillShell, a macOS Seatbelt sandbox (`sandbox-exec` profile: write only to the workspace, temp and allowed dirs; network on/off), secret scrubbing of the child env, WebFetch (HTML to Markdown with htmd, size caps) | `register_all(&mut ToolRegistry, ExecOptions)`, `ShellManager` |
| 5 | keel-agent | The turn loop: request from the context engine, stream to events, assemble, run tool calls (read-only ones in parallel, others in order), permission gate (policy, then the approver bridged through events and `answer_permission`), hooks around tools and prompts, one ToolResults message per assistant message, continue on max_tokens/pause_turn, refusals, interrupts that keep the transcript valid (error results for unfinished calls), steering queue, budgets (turns, money), TodoWrite tool, the base system prompt (written fresh), SessionHost + HostFactory + AgentSpawner implementations | `AgentDeps`, `SessionOptions`, `AgentSession::start(deps, opts) -> Arc<AgentSession>`, `AgentSession::run_once(input) -> TurnOutcome` (print mode, subagents), `Spawner::new(deps)` |
| 6 | keel-context | Projection of events into the transcript, token accounting calibrated by reported usage, budgets, compaction (cheap model, background at 60%, block past 75%, keep up to the last two turns if they fit in 10%, summaries that separate done from proposed actions), compaction shapes that respect preserved thinking (read Breaking change 3 of the model-migration guide), large tool outputs truncated and spilled to files | `DefaultContextEngine::new(ContextConfig)` |
| 7 | keel-store | Append-only JSONL per session (fsync policy, torn-line recovery), SQLite index (rusqlite bundled) for list/search, resume, fork at seq, titles, Markdown export; checkpoints: per-turn whole-worktree git snapshots under `refs/keel/checkpoints/...` via a temporary index (never pushed), per-file snapshots outside git, restore | `FileStore::open(dir)`, `GitCheckpointer::new(project_root, data_dir, session_id)` |
| 8 | keel-policy | Permission rule parsing and matching (Claude Code syntax, globs, domains, MCP names), mode logic, bash command analysis (split `&&`, `;`, `||`, pipes and subshells; each part must pass; read-only command list; dangerous-command denylist), persisted "always allow" rules (`.keel/permissions.toml`, `~/.config/keel/permissions.toml`), Claude-Code-compatible command hooks (JSON on stdin, exit 2 blocks with stderr, JSON decisions on stdout, timeouts) | `RulePolicy::new(...)`, `CommandHooks::new(HooksConfig, cwd)` |
| 9 | keel-ext | Instruction files (CLAUDE.md, AGENTS.md, KEEL.md; user, project, local and directory scopes; `@path` imports), skills (`~/.claude/skills`, `.claude/skills`, plugin skills; frontmatter via yaml-rust2; a `Skill` tool that loads one on demand; names and descriptions listed in the prompt), slash commands, custom agents, settings.json import, per-project memory (`MEMORY.md` index) | `load(cwd, &ExtOptions) -> ExtensionSet`, `SkillTool::new(Arc<ExtensionSet>)` |
| 10 | keel-mcp | MCP client, hand-rolled JSON-RPC 2.0: stdio and streamable HTTP, initialize, tools/list with paging, tools/call, list_changed, timeouts, `.mcp.json` and config servers, env expansion, tools named `mcp__server__tool`; and the ACP agent side (`keel acp` over stdio: initialize, session/new, session/load, session/prompt, session/update, session/request_permission, session/cancel), built on `HostFactory` | `McpManager::start(servers, cwd)`, `.register_tools(&mut ToolRegistry)`, `acp::serve_stdio(Arc<dyn HostFactory>)` |
| 11 | keel-swarm | Task tool (sync and background, agent types from ExtensionSet, tool subsets, model override, depth cap), TaskOutput/wait for background tasks, git worktrees (create on `keel/<id>` branches, diff stat, merge, clean up), a shared swarm board (claim, update, list), the lead prompt for `keel swarm` | `register_all(&mut ToolRegistry, SpawnerHandle, SwarmOptions)` |
| 12 | keel-tui | ratatui + crossterm, inline viewport with finished messages pushed into the terminal's scrollback (Codex-style), streaming Markdown with syntax highlighting, tool cards and diffs, approval prompts, a multi-line editor with history, paste, `@file` and `/command` completion, status line (model, mode, context %, cost, cache hits), subagent tree, Esc to interrupt, Shift+Tab to cycle modes | `run(Arc<dyn SessionHost>, TuiContext) -> anyhow::Result<TuiExit>` |
| lead | keel-cli | The `keel` binary: composition root, config loading and merging, `-p` print mode with `--output-format text|json|stream-json`, `--resume`/`--continue`/`--fork`, `keel acp`, `keel swarm`, `keel models`, exit codes | — |

Every crate depends on `keel-core` only (plus external crates), so all twelve
build and test alone against the core traits and the `testing` doubles. Only
keel-cli wires them together.

State on 2026-12-21 (round one of the swarm, six agents and the lead, with the
gates clean and 271 tests): keel-anthropic, keel-openai, keel-tools (Read,
Write, Edit, Glob, Grep, LS; no MultiEdit or ApplyPatch yet), keel-exec (Bash
with timeouts, cancel, truncation and spill, env scrubbing; no sandbox,
background shells or WebFetch yet), keel-agent (the loop, permissions through
`Approver`, TodoWrite, the base prompt; no hooks, steering or spawner yet, and
a compaction call's usage is not counted, since `Compaction` carries none),
keel-context, keel-store (JSONL sessions; no SQLite index or checkpoints yet),
keel-ext (instruction files with `@` imports; no skills, commands, agents or
settings import yet) and keel-tui (a raw-mode line editor with bracketed paste,
a renderer and a terminal approver, not the ratatui viewport) are written, and
keel-cli runs them: a prompt, `-p`, `--resume`, `--continue`, `models`,
`sessions`. keel-policy, keel-mcp and keel-swarm are stubs. The Irie profile
below is live on the owner's machine with `args` for the local model.

State on 2026-12-29: keel-policy has the rules (`load`, `RulePolicy`) and the
command analysis, but no hooks and no persisted "always allow"; keel-exec has the
Seatbelt sandbox (`Sandbox`), keel-core the `PermissionPolicy` and `PathGuard`
traits they plug into. The order of what is left is in docs/ROADMAP.md, which
wins over the lists here.

State on the evening of 2026-12-29 (round two of the swarm: twelve agents,
each reviewed by another, and the lead): no crate is a stub any more.
keel-policy, keel-mcp (client and server) and keel-swarm (`Task`, worktrees)
are written. Of what the list of 2026-12-21 calls missing, all is there but
the ratatui viewport of row 12: keel-tui is still the line editor and
renderer, with a new look. Three crates were added under the same rule,
keel-core and external crates only: keel-hooks (the hook table and its
runner), keel-acp (the Agent Client Protocol server behind `keel acp`) and
keel-checkpoint (checkpoints and rewind). Row 7 of the table gave checkpoints
to keel-store and a temporary index; as built, the copies are in a git
repository of keel's own, keel lists the project itself, and no git it starts
is told of the project. keel-cli wires the other sixteen crates. What a user
gets is in docs/PARITY.md and [docs/guide](guide/README.md).

Wave 2, after integration: an eval runner (keel vs. Claude Code vs. others on
the same tasks), a daemon with resumable streams (sequence numbers, `after`,
snapshot fallback, 20 s heartbeats: the T3 Code patterns in the
`t3-code-internals` skill), and an Irie profile:

```toml
[profiles.keel]
harness = "generic"
command = "keel"
task = "arg"
```

## 5. Rules for every agent

- Work only inside your crate's directory. Never edit the root `Cargo.toml`,
  `Cargo.lock` or another crate. Never run `cargo add`, `cargo update` or
  workspace-wide `cargo fmt`. Need a crate that is not in
  `[workspace.dependencies]`? Say so in your report; do without meanwhile.
- Gates for your crate, before you report: `cargo fmt -p <crate> -- --check`,
  `cargo clippy -p <crate> --all-targets -- -D warnings`, `cargo test -p <crate>`.
  Prefix with `nice -n 10`; when Gabriel says the owner is at the Mac, also
  `CARGO_BUILD_JOBS=4`.
- Tests never sleep or poll: `#[tokio::test(start_paused = true)]`, `Notify`,
  `oneshot`. Fake outside APIs with axum on `127.0.0.1:0`. No network in tests.
- No `unwrap`/`expect` outside tests. Errors are classified once.
- Don't commit; the lead reviews and commits per crate.
- Report: what you built, the public API, test count, what is stubbed or left.

## 6. Claude API facts the providers and the loop need

From the `claude-api` skill (Dec 2026; its files were under
`/private/tmp/claude-501/bundled-skills/2.1.340/cc3cb2c6533928af22d80de49047fbfe/claude-api/`
in the lead session: `curl/examples.md`, `shared/tool-use-concepts.md`,
`shared/prompt-caching.md`, `shared/model-migration.md`,
`shared/agent-design.md`, `shared/error-codes.md`, `shared/anthropic-cli.md`).
There is no official Rust SDK: use raw HTTP (reqwest).

- Models: `claude-opus-5-5` (default; $4/$20 per MTok, cache reads $0.20,
  1M context, 128K output), `claude-sonnet-5-5` ($2/$10, cache reads $0.10),
  `claude-haiku-5-5` ($0.10/$0.50 for prompts up to 100K tokens, $0.50/$2.50
  beyond), `claude-fable-5-2` ($8/$40, cache reads $0.20). Cache reads are not
  a fixed share of input (a twentieth on Opus and Sonnet 5.5, a fortieth on
  Fable 5.2), so `Pricing` carries them as a price of their own; 5-minute
  cache writes cost 1.25x input, 1-hour writes 2x. Never append date suffixes.
  The Models API (`GET /v1/models`) reports `max_input_tokens`, `max_tokens`
  and `capabilities` per model: fill `ModelInfo` from it rather than a table.
- Thinking: `{type: "adaptive"}`; on Opus 5.5 it cannot be disabled
  (`disabled` and `budget_tokens` return 400); depth via
  `output_config: {effort}`, whose default on Opus 5.5 is `medium`, so set it
  (`xhigh` suits coding). `display: "summarized"` to show reasoning,
  `"updates"` for progress notes (beta `thinking-display-updates-2026-08-18`).
  On Sonnet 5.5, `thinking: {type: "between_tools"}` is how thinking is turned
  off (`ThinkingMode::Off` maps to it there, and to low effort on Opus 5.5).
- No `temperature`/`top_p`/`top_k` (400 from API version 2026-10-21). No
  assistant prefill. Forced `tool_choice` `any`/`tool` returns 400 on Opus 5.5:
  use `auto`.
- Preserved thinking: thinking blocks are bound to the model and the
  conversation; pass them back unchanged; keep history append-only; editing
  history can 400 or drop blocks.
- Caching: render order tools, system, messages; up to 4 `cache_control`
  breakpoints; check `usage.cache_read_input_tokens`. To find out why a
  request missed the cache, send `diagnostics: {previous_message_id}` and read
  the diagnosis in the response. Mid-conversation `{"role": "system"}`
  messages keep the cached prefix: each must follow a user message and never
  be `messages[0]`. A reminder meant for one turn carries
  `clear_at: "next_user_message"` (beta
  `mid-conversation-system-clear-at-2026-08-21`): the API drops it from the
  model's view after the next user message while the history stays
  append-only. Never delete an earlier copy yourself; that breaks the prefix
  and preserved thinking.
- Streaming with client tools: set `eager_input_streaming: true` per tool;
  the partial JSON may be truncated, so validate each parsed input against the
  schema before running and treat failure as an error tool_result.
- Parallel tool calls: return all `tool_result` blocks in one user message.
- Refusals: `stop_reason: "refusal"` with `stop_details`; send beta
  `server-side-fallback-2026-07-01` with `fallbacks: "default"`.
- Fast mode: `speed: "fast"` on Opus 5.5 ($8/$40).
- Errors: 429 with `retry-after`, 529 overloaded, 5xx: retry with backoff.
