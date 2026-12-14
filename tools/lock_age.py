# Check every [[package]] in Cargo.lock against the two-week rule: a crates.io
# version must have been published at least 14 days before the day given (the
# day the lock was made; default today, UTC). Transitive crates break the rule
# quietly, since a fresh lock takes the newest of everything.
#
# Usage: python3 -I tools/lock_age.py [--as-of YYYY-MM-DD] [--json OUT]
# Prints one line per package that is too young, with the newest release that
# qualifies (pin it with `cargo update -p NAME@VER --precise OLDER`), or says
# that every package passes. Reads crates.io's paginated versions endpoint with
# a generic User-Agent, at most one request a second (its crawler policy), and
# caches answers in tools/.lock_age_cache.json so a rerun is quick. Known
# exceptions go in tools/lock_age_allow.txt, one a line as `NAME VERSION  # why`:
# they are reported, not counted. Exit 1 when a package is too young, 2 when a
# lookup failed.
import json, sys, time, urllib.request, urllib.error, datetime, re, pathlib

args = sys.argv[1:]
as_of = datetime.datetime.now(datetime.timezone.utc).date()
out_json = None
while args:
    a = args.pop(0)
    if a == "--as-of":
        as_of = datetime.date.fromisoformat(args.pop(0))
    elif a == "--json":
        out_json = args.pop(0)
    else:
        sys.exit(f"unknown argument {a!r}")
cutoff = as_of - datetime.timedelta(days=14)

allowed = {}
allow_path = pathlib.Path("tools/lock_age_allow.txt")
if allow_path.exists():
    for line in allow_path.read_text().splitlines():
        body, _, why = line.partition("#")
        fields = body.split()
        if len(fields) == 2:
            allowed[(fields[0], fields[1])] = why.strip()

lock = pathlib.Path("Cargo.lock").read_text()
pkgs = []
for block in lock.split("[[package]]")[1:]:
    name = re.search(r'^name = "([^"]+)"', block, re.M)
    ver = re.search(r'^version = "([^"]+)"', block, re.M)
    src = re.search(r'^source = "([^"]+)"', block, re.M)
    if name and ver and src and "crates.io" in src.group(1):
        pkgs.append((name.group(1), ver.group(1)))

cache_path = pathlib.Path("tools/.lock_age_cache.json")
cache = json.loads(cache_path.read_text()) if cache_path.exists() else {}

def versions(name):
    if name in cache:
        return cache[name]
    url = f"https://crates.io/api/v1/crates/{name}/versions?per_page=100&sort=date"
    req = urllib.request.Request(url, headers={"User-Agent": "lock-age-check/0.1"})
    for attempt in range(3):
        try:
            with urllib.request.urlopen(req, timeout=30) as r:
                data = json.load(r)
            break
        except urllib.error.HTTPError as e:
            if e.code == 429 and attempt < 2:
                time.sleep(10); continue
            raise
        except Exception:
            if attempt < 2:
                time.sleep(3); continue
            raise
    vs = [{"num": v["num"], "date": v["created_at"][:10], "yanked": v["yanked"]} for v in data["versions"]]
    cache[name] = vs
    cache_path.write_text(json.dumps(cache))
    time.sleep(1.0)
    return vs

young, failed, allowed_hits, report = [], [], [], {}
for i, (name, ver) in enumerate(pkgs):
    try:
        vs = versions(name)
    except Exception as e:
        failed.append((name, ver, str(e)))
        print(f"{name} {ver}\tLOOKUP FAILED: {e}", flush=True)
        continue
    mine = next((v for v in vs if v["num"] == ver), None)
    date = datetime.date.fromisoformat(mine["date"]) if mine else None
    report[f"{name}@{ver}"] = {"date": mine["date"] if mine else None}
    if date is None:
        failed.append((name, ver, "version not listed in the first 100"))
        print(f"{name} {ver}\tNOT LISTED (older than the newest 100 releases: fine)", flush=True)
        continue
    if date > cutoff:
        older = [v for v in vs if not v["yanked"] and "-" not in v["num"]
                 and datetime.date.fromisoformat(v["date"]) <= cutoff
                 and v["num"].split(".")[0] == ver.split(".")[0]]
        pick = older[0]["num"] if older else "none in this major"
        if (name, ver) in allowed:
            allowed_hits.append((name, ver, mine["date"], allowed[(name, ver)]))
            print(f"{name} {ver}\tALLOWED (published {mine['date']}, cutoff {cutoff}): {allowed[(name, ver)]}", flush=True)
        else:
            young.append((name, ver, mine["date"], pick))
            print(f"{name} {ver}\tTOO YOUNG (published {mine['date']}, cutoff {cutoff}); older that qualifies: {pick}", flush=True)
    if (i + 1) % 50 == 0:
        print(f"... {i + 1}/{len(pkgs)} checked", flush=True)

print(f"\nchecked {len(pkgs)} crates.io packages as of {as_of} (cutoff {cutoff}): {len(young)} too young, {len(allowed_hits)} allowed, {len(failed)} not checked")
for name, ver, date, pick in young:
    print(f"  cargo update -p {name}@{ver} --precise {pick}")
if out_json:
    pathlib.Path(out_json).write_text(json.dumps({"as_of": str(as_of), "young": young, "allowed": allowed_hits, "failed": failed}, indent=1))
sys.exit(1 if young else (2 if any(f[2] != "version not listed in the first 100" for f in failed) else 0))
