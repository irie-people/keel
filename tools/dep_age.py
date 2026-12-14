# Pick, for each crate named on the command line, its newest release that is
# at least two weeks old on crates.io (the owner's rule), skipping yanked and
# pre-releases. Prints one line per crate and writes picked.json (version,
# date, licence, newest, repository, description) to the current folder.
# Temporary dev glue from the lead session, 2026-12-09; its output for the
# workspace's direct crates is tools/dep_versions.json.
# Usage: python3 -I tools/dep_age.py tokio serde ...
import json, sys, time, urllib.request, datetime
cutoff = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=14)
out = {}
for n in sys.argv[1:]:
    def get(url):
        return json.load(urllib.request.urlopen(urllib.request.Request(url, headers={"User-Agent": "dep-age-check/0.1"}), timeout=20))
    try:
        vs = get(f"https://crates.io/api/v1/crates/{n}/versions?per_page=100&sort=date")["versions"]
        time.sleep(0.3)
        meta = get(f"https://crates.io/api/v1/crates/{n}")["crate"]
    except Exception as e:
        print(f"{n}\tERROR {e}"); continue
    best = None
    for v in vs:
        num = v["num"].split("+")[0]
        if v["yanked"] or "-" in num: continue
        ts = datetime.datetime.fromisoformat(v["created_at"].replace("Z", "+00:00"))
        if ts <= cutoff and (best is None or ts > best[1]): best = (v, ts)
    newest = meta.get("max_stable_version")
    if best:
        v, ts = best
        out[n] = {"version": v["num"].split("+")[0], "date": v["created_at"][:10], "license": v.get("license"), "newest": newest, "repo": meta.get("repository"), "desc": (meta.get("description") or "").strip()[:90]}
        print(f"{n}\t{out[n]['version']}\t{out[n]['date']}\tnewest={newest}\t{v.get('license')}")
    else:
        print(f"{n}\tNONE-OLD-ENOUGH newest={newest}")
    time.sleep(0.3)
json.dump(out, open("picked.json", "w"), indent=1)
