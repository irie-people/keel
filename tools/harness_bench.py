#!/usr/bin/env python3
"""Keel against Claude Code: the same tasks, the same local model, the same score.

    harness_bench.py --bench DIR --out DIR [--harness claude,keel] [--sets planted,hard]
                     [--fixtures a,b] [--runs N] [--keel PATH] [--url URL] [--model NAME]

DIR of --bench is a checkout holding the `bench` package (its fixtures, its
hidden tests and its scoring, bench/jobs/coding.py). Temporary glue until the
eval runner of HANDOFF wave 2 is written in Rust.

Each run gets a fresh copy of the fixture in a temp folder, its own home and its
own harness state, so nothing of the user's is read or written. Claude Code runs
as the bench always runs it, and keel in acceptEdits, each with its commands in
its own sandbox. Tokens and passes hold on a shared model server; times only
mean something while nobody else is using it.
Harnesses take turns task by task, so a slow spell of the machine hits both.
"""
import argparse
import json
import os
import shutil
import sys
import tempfile
import time


def keel_env(coding, work):
    env = {k: os.environ[k] for k in coding.ENV_KEEP if k in os.environ}
    for name, var in (("home", "HOME"), ("keel", "KEEL_HOME"), ("tmp", "TMPDIR")):
        env[var] = os.path.join(work, name)
        os.makedirs(env[var], exist_ok=True)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return env


def keel_config(work, a):
    os.makedirs(os.path.join(work, "keel", "config"), exist_ok=True)
    with open(os.path.join(work, "keel", "config", "config.toml"), "w", encoding="utf-8") as f:
        f.write(f'[providers.ollama]\nkind = "ollama"\nbase_url = "{a.url}"\nnum_ctx = {a.context}\n')


def keel_usage(work):
    """Tokens, model calls and tool calls, from the session log keel kept."""
    out = {"input": 0, "output": 0, "first_input": None, "calls": 0, "tools": 0, "tool_errors": 0}
    for dp, _, fns in os.walk(os.path.join(work, "keel")):
        for fn in sorted(f for f in fns if f.endswith(".jsonl")):
            for line in open(os.path.join(dp, fn), encoding="utf-8"):
                e = json.loads(line)
                if e.get("kind") == "assistant_message":
                    u = e["response"]["usage"]
                    out["calls"] += 1
                    out["input"] += u["input_tokens"]
                    out["output"] += u["output_tokens"]
                    if out["first_input"] is None:
                        out["first_input"] = u["input_tokens"]
                elif e.get("kind") == "tool_finished":
                    out["tools"] += 1
                    out["tool_errors"] += bool(e.get("is_error"))
    return out


def run_keel(coding, fixture, a):
    meta = coding.parse_task(os.path.join(fixture, "TASK.md"))
    work = tempfile.mkdtemp(prefix="bench-keel-")
    repo = coding.copy_fixture(fixture, os.path.join(work, "repo"))
    before = coding.tree_hashes(repo)
    keel_config(work, a)
    argv = [a.keel, "-p", "--permission-mode", "acceptEdits", "--model", f"ollama/{a.model}", meta["task"]]
    r = coding.run_claude(argv, repo, keel_env(coding, work), a.timeout)
    tests = coding.run_tests(repo)
    if meta["kind"] != "write-test":
        tests = coding.with_hidden(fixture, repo, tests)
    ok, why, _ = coding.score(meta, repo, before, tests)
    out = {"pass": ok, "why": why, "wall_s": r["wall_s"], "timed_out": r["timed_out"], "rc": r["rc"],
           "usage": keel_usage(work), "answer": r["stdout"][-1500:], "stderr": r["stderr"][-1500:]}
    sessions = os.path.join(a.out, "keel-sessions")
    os.makedirs(sessions, exist_ok=True)
    for dp, _, fns in os.walk(os.path.join(work, "keel")):
        for fn in fns:
            if fn.endswith(".jsonl"):
                shutil.copy(os.path.join(dp, fn), os.path.join(sessions, f"{os.path.basename(fixture)}-{fn}"))
    shutil.rmtree(work, ignore_errors=True)
    return out


def run_claude(coding, fixture, a):
    r = coding.run_fixture(fixture, a.url, a.model, a.claude, max_turns=60, timeout=a.timeout, context=a.context)
    u = r["usage"]
    return {"pass": r["pass"], "why": r["why"], "wall_s": r["wall_s"], "timed_out": r["timed_out"], "rc": r["claude_rc"],
            "usage": {"input": u.get("input_tokens", 0) + u.get("cache_read_input_tokens", 0)
                      + u.get("cache_creation_input_tokens", 0),
                      "output": u.get("output_tokens", 0), "calls": r["num_turns"]}}


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--bench", required=True)
    p.add_argument("--out", required=True)
    p.add_argument("--harness", default="claude,keel")
    p.add_argument("--sets", default="planted,hard")
    p.add_argument("--fixtures", default="")
    p.add_argument("--runs", type=int, default=1)
    p.add_argument("--keel", default=shutil.which("keel"))
    p.add_argument("--claude", default=shutil.which("claude"))
    p.add_argument("--url", default="http://127.0.0.1:11434")
    p.add_argument("--context", type=int, default=65536, help="match what the server has loaded, or it loads the model again")
    p.add_argument("--model", default="qwen4:35b-a3b-ud-q4_K_XL")
    p.add_argument("--timeout", type=int, default=600)
    a = p.parse_args()
    sys.path.insert(0, os.path.expanduser(a.bench))
    from bench.jobs import coding

    root = os.path.join(os.path.expanduser(a.bench), "bench", "fixtures")
    want = set(filter(None, a.fixtures.split(",")))
    fixtures = [f for s in a.sets.split(",") for f in coding.list_fixtures(os.path.join(root, s))]
    fixtures = [f for f in fixtures if not want or os.path.basename(f) in want]
    os.makedirs(a.out, exist_ok=True)
    runners = {"claude": run_claude, "keel": run_keel}
    rows = []
    for n in range(a.runs):
        for i, f in enumerate(fixtures):
            order = a.harness.split(",")
            if (i + n) % 2:
                order = order[::-1]
            for h in order:
                r = dict(harness=h, fixture=os.path.basename(f), set=os.path.basename(os.path.dirname(f)), run=n,
                         **runners[h](coding, f, a))
                rows.append(r)
                with open(os.path.join(a.out, "rows.jsonl"), "a", encoding="utf-8") as out:
                    out.write(json.dumps(r) + "\n")
                u = r["usage"]
                print(f"{time.strftime('%H:%M:%S')} {h:6} {r['fixture']:10} {'PASS' if r['pass'] else 'FAIL'} "
                      f"{r['wall_s']:6.1f}s calls={u['calls']} in={u['input']} out={u['output']} {r['why'][:90]}", flush=True)
    print()
    for h in a.harness.split(","):
        rs = [r for r in rows if r["harness"] == h]
        walls = sorted(r["wall_s"] for r in rs)
        print(f"{h:6} {sum(r['pass'] for r in rs)}/{len(rs)} pass, median {walls[len(walls) // 2]:.0f}s, "
              f"total {sum(walls):.0f}s, in {sum(r['usage']['input'] for r in rs):,} out {sum(r['usage']['output'] for r in rs):,}")


if __name__ == "__main__":
    main()
