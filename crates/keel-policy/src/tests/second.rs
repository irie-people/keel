//! For each way past the fixes that the second review found, two more inputs
//! of the same kind.

use crate::shell::{analyse, only_reads};
use crate::{Bases, Fit, RuleList, RulePolicy, Rules, Sources, fit, load};
use keel_core::permission::{Decision, PermissionMode, PermissionPolicy, PolicyCall};
use keel_core::tool::AccessKind;
use regex::Regex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const HOME: &str = "/home/alice";

fn cwd() -> PathBuf {
    PathBuf::from(HOME).join("project")
}

fn policy(deny: &[&str]) -> RulePolicy {
    let rules = load(&Sources {
        home: HOME.into(),
        cwd: cwd(),
        own: RuleList {
            deny: deny.iter().map(|s| s.to_string()).collect(),
            ..RuleList::default()
        },
        claude: false,
        extra: Vec::new(),
        trust_project: false,
    })
    .unwrap();
    RulePolicy::new(rules, HOME.into()).in_dir(cwd())
}

fn call<T>(
    tool: &str,
    input: Value,
    at: &Path,
    mode: PermissionMode,
    f: impl FnOnce(&PolicyCall<'_>) -> T,
) -> T {
    let paths: Vec<PathBuf> = input
        .get("file_path")
        .and_then(Value::as_str)
        .map(|p| keel_core::util::absolute(at, p))
        .into_iter()
        .collect();
    f(&PolicyCall {
        tool,
        input: &input,
        access: if tool == "Bash" {
            AccessKind::Execute
        } else {
            AccessKind::Write
        },
        paths: &paths,
        cwd: at,
        mode,
        contained: false,
    })
}

fn bash(p: &RulePolicy, command: &str, mode: PermissionMode) -> Decision {
    let input = json!({ "command": command });
    call("Bash", input, &cwd(), mode, |c| p.evaluate(c))
}

fn none_read(commands: &[&str]) {
    let p = policy(&[]);
    for command in commands {
        let got = bash(&p, command, PermissionMode::Plan);
        assert_ne!(got, Decision::Allow, "{command:?}");
    }
}

/// With `rule` accepted, `command` still asks.
fn asks(rule: &str, commands: &[&str]) {
    let p = policy(&[]);
    p.allow_for_session(rule).unwrap();
    for command in commands {
        let got = bash(&p, command, PermissionMode::Default);
        assert_eq!(got, Decision::Ask, "{rule}: {command:?}");
    }
}

#[test]
fn joined_lines() {
    none_read(&[
        "sort -\\\no out.txt in.txt",
        "echo \"$\\\n{PATH:=5}\"; ls",
        // A comment does not join, whatever the line end looks like.
        "ls # x \\\nrm -rf src",
    ]);
    let p = policy(&["Bash(rm:*)"]);
    for command in ["echo \"`r\\\nm -rf x`\"", "ls # x \\\nrm -rf src"] {
        let got = bash(&p, command, PermissionMode::BypassPermissions);
        assert!(matches!(got, Decision::Deny { .. }), "{command:?}");
    }
}

#[test]
fn a_denied_command_is_looked_for_in_every_line_that_cannot_be_read() {
    let p = policy(&["Bash(rm:*)"]);
    for command in [
        "if true; then { rm x; }; fi",
        "case x in x) r''m -rf src;; esac",
        "echo \"$(printf '(' ; /bin/rm x)\"",
        "cat <<EOF\n$(rm x)\nEOF",
    ] {
        let got = bash(&p, command, PermissionMode::BypassPermissions);
        assert!(matches!(got, Decision::Deny { .. }), "{command:?}");
    }
}

#[test]
fn redirections() {
    none_read(&[
        "echo x >&-1",
        "cat <>out.txt",
        "ls >",
        "ls > ; cat a",
        "echo x {PATH}>/dev/null; ls",
        "ls >>& out.txt",
    ]);
}

#[test]
fn connections() {
    none_read(&[
        "wc -l < \"/dev/tcp/$H/80\"",
        "cat 0</dev/udp/192.0.2.1/53",
        "cat < $SOURCE",
    ]);
}

#[test]
fn settings() {
    none_read(&[
        "echo ${PATH:=bin}; ls",
        "echo \"$[PATH=1]\"; ls",
        "[[ PATH=5 -eq 5 ]]; ls",
        "test -v 'a[$(rm x)]'",
        "for PATH in ./bin; do ls; done",
        "printf \"%'n\" PATH; ls",
    ]);
}

#[test]
fn options_and_names_of_readers() {
    none_read(&[
        "uniq -c a.txt -- b.txt",
        "uniq -f -- a.txt -out",
        "sort in.txt --out=x",
        "sort -T /tmp/x in.txt --compress-prog=sh",
        "file -m magic -C",
        "tail --pid-file=x a",
        "diff -l a b",
        "cat() { rm x; }; cat",
        "ls () ( rm x ); ls",
    ]);
}

#[test]
fn everyday_reads_stay_reads() {
    let p = policy(&[]);
    for command in [
        "ls -la src | head -20",
        "ls -1 && wc -l a.txt",
        "grep -rn -A3 -e -x src 2>/dev/null",
        "find . -type f -name '*.rs' -mtime -7",
        "git log --oneline -n 5 HEAD~3..HEAD",
        "git status -uall && git diff --stat --cached",
        "[ a -eq 1 ] && test -n \"$HOME\"",
        "{ cat a.txt; head -n 5 b.txt; } 2>/dev/null",
        "cat ${HOME}/notes.txt",
        "sort -t, -k2 in.txt | uniq -c",
        "cat <&0",
    ] {
        let got = bash(&p, command, PermissionMode::Plan);
        assert_eq!(got, Decision::Allow, "{command:?}");
    }
}

#[test]
fn prefixes_cover_only_their_listed_words() {
    asks(
        "Bash(cargo build:*)",
        &[
            "cargo build --target-dir /tmp/x",
            "cargo build -Zunstable-options",
            "cargo build --out-dir /tmp/x",
        ],
    );
    asks(
        "Bash(cargo test:*)",
        &[
            "cargo test -- --logfile /home/alice/.zshrc",
            "cargo test -C /tmp/other",
        ],
    );
    asks("Bash(git status:*)", &["git status --output=x"]);
    asks(
        "Bash(git:*)",
        &["git log --output=x", "git diff --ext-diff"],
    );
    asks("Bash(gh pr view:*)", &["gh pr view 1 --web"]);
    let p = policy(&[]);
    p.allow_for_session("Bash(cargo test:*)").unwrap();
    for command in [
        "cargo test -p x --features a -- --nocapture",
        "cd src && cargo test -j4 name",
    ] {
        let got = bash(&p, command, PermissionMode::Default);
        assert_eq!(got, Decision::Allow, "{command:?}");
    }
}

#[test]
fn a_command_rule_fits_whole_only_alone() {
    let bases = Bases {
        home: HOME.into(),
        root: cwd(),
        cwd: cwd(),
    };
    let fits = |rule: &str, command: &str| {
        let input = json!({ "command": command });
        call("Bash", input, &cwd(), PermissionMode::Default, |c| {
            fit(rule, c, &bases).unwrap()
        })
    };
    for command in [
        "git status && true",
        "git status | tee x",
        "git status *",
        "nohup git status",
        "git status --output=x",
    ] {
        assert_eq!(fits("Bash(git status:*)", command), Fit::Part, "{command}");
    }
    assert_eq!(fits("Bash(git status:*)", "git status -sb"), Fit::Whole);
    assert_eq!(fits("Bash(psql)", "psql"), Fit::Whole);
    assert_eq!(fits("Bash(psql)", "psql < a.sql"), Fit::Part);
}

/// A repository whose git folder has another name, outside every temp folder.
fn separate() -> (tempfile::TempDir, PathBuf) {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/policy-test");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(&base).unwrap();
    let home = dir.path().canonicalize().unwrap();
    let project = home.join("project");
    std::fs::create_dir_all(home.join("store/worktrees/w")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join(".git"), "gitdir: ../store/worktrees/w\n").unwrap();
    std::fs::write(home.join("store/worktrees/w/commondir"), "../..\n").unwrap();
    (dir, project)
}

#[test]
fn what_git_reads_its_config_from_is_closed() {
    let (dir, project) = separate();
    let home = dir.path().canonicalize().unwrap();
    let p = RulePolicy::new(Rules::default(), home.clone()).in_dir(project.clone());
    let closed: Vec<Regex> = p
        .unwritable()
        .iter()
        .map(|s| Regex::new(&format!("(?i){s}")).unwrap())
        .collect();
    let is_closed = |path: &Path| closed.iter().any(|r| r.is_match(&path.to_string_lossy()));
    for path in [
        "store/config",
        "store/hooks/pre-commit",
        "store/commondir",
        "store/worktrees/w/config.worktree",
        "store/worktrees/w/gitdir",
        "project/.git",
        "project/.git/gitdir",
        "project/.git/worktrees/w/commondir",
    ] {
        assert!(is_closed(&home.join(path)), "{path}");
        let input = json!({ "file_path": home.join(path) });
        let got = call("Write", input, &project, PermissionMode::Auto, |c| {
            p.evaluate(c)
        });
        assert_eq!(got, Decision::Ask, "{path}");
    }
    // What `add`, `commit`, `checkout -b` and `stash` write stays open.
    for path in [
        "store/objects/ab/cdef",
        "store/refs/heads/topic",
        "store/refs/stash",
        "store/logs/HEAD",
        "store/worktrees/w/index.lock",
        "store/worktrees/w/HEAD",
        "store/worktrees/w/COMMIT_EDITMSG",
        "project/.git/index",
        "project/.git/refs/heads/topic",
    ] {
        assert!(!is_closed(&home.join(path)), "{path}");
    }
}

#[test]
fn a_session_rule_keeps_out_of_git_folders_and_other_directories() {
    asks(
        "Bash(cp:*)",
        &["cp a .git/commondir", "cp a .git/info/exclude"],
    );
    asks(
        "Bash(python3 a.py)",
        &[
            "cd src || python3 a.py",
            "cd src; python3 a.py",
            "true && cd src && python3 a.py",
            "cd src/../.. && python3 a.py",
            "cd -- /tmp && python3 a.py",
        ],
    );
    asks(
        "Bash(psql)",
        &[
            "echo x | while true; do psql; done",
            "{ true; psql; } < a.sql",
            "exec < a.sql; psql",
        ],
    );
    asks("Bash(rm -r notes)", &["rm -r 'notes '"]);
    asks("Bash(rm a~)", &["rm a~"]);
}

#[test]
fn a_read_deny_sees_past_a_cd_that_is_undone() {
    let p = policy(&["Read(~/closed/**)"]);
    for command in [
        "(cd src); cat ../closed/a",
        "cd nosuch; cat ../closed/a",
        "cd src && true; cd .. ; cat ../closed/a",
    ] {
        let got = bash(&p, command, PermissionMode::BypassPermissions);
        assert!(matches!(got, Decision::Deny { .. }), "{command:?}");
    }
}

/// A `--` that an option takes as its value ends nothing.
#[test]
fn a_double_dash_taken_as_a_value_ends_nothing() {
    let reads = |line: &str| only_reads(&analyse(line));
    for line in [
        "sort -T -- -o out in",
        "sort -k -- -oout in",
        "sort --key -- --output=out in",
        "rg -g -- --pre=./pre.sh x .",
        "rg -nA -- --pre=./pre.sh x .",
        "rg --glob -- --pre=./pre.sh x .",
        "rg --sort -- --pre=./pre.sh x .",
        "git log -S -- --output=out",
        "git log -pG -- --output=out",
        "git log --author -- --output=out",
        "git diff --unified -- --output=out",
        "uniq -w -f in out",
        "uniq -f -- in out",
    ] {
        assert!(!reads(line), "{line}");
    }
    for line in [
        "git log --oneline -- src/main.rs",
        "git diff --stat -- a.rs",
        "git log -p -- a.rs",
        "git diff --cached -- a.rs",
        "grep -rn -- pattern .",
        "rg -n -- pattern src",
        "grep -e foo -- file",
        "rg --glob=a.rs -- x",
        "sort -t: -- a",
        "printf -- '- %s\\n' a",
    ] {
        assert!(reads(line), "{line}");
    }
    assert!(!reads("printf -- * x"));
}

#[test]
fn a_prefix_is_not_dodged_by_a_double_dash_in_a_value_place() {
    let p = policy(&[]);
    for (rule, command) in [
        ("Bash(cargo test:*)", "cargo test -p -- --release"),
        ("Bash(cargo test:*)", "cargo test --features -- --workspace"),
        ("Bash(cargo test:*)", "cargo test -- --skip -- --logfile x"),
        ("Bash(git commit:*)", "git commit -m -- --no-verify"),
        ("Bash(mkdir:*)", "mkdir -m -- -p a"),
    ] {
        p.allow_for_session(rule).unwrap();
        let got = bash(&p, command, PermissionMode::Default);
        assert_eq!(got, Decision::Ask, "{command}");
    }
    let got = bash(
        &p,
        "cargo test -p x -- --nocapture",
        PermissionMode::Default,
    );
    assert_eq!(got, Decision::Allow);
}

#[test]
fn a_deny_sees_the_command_past_the_words_an_option_takes() {
    let p = policy(&["Bash(rm:*)", "Read(~/closed/**)"]);
    for command in [
        "sudo -nu bob rm x",
        "sudo --user bob rm x",
        "bash -c -- 'rm x'",
        "bash -ec 'rm x'",
        "bash -c -o errexit 'rm x'",
        "cd -P ~/closed && cat a",
        "cd -- ~/closed && cat a",
    ] {
        let got = bash(&p, command, PermissionMode::BypassPermissions);
        assert!(matches!(got, Decision::Deny { .. }), "{command:?}");
    }
}

#[test]
fn only_a_file_that_counts_turns_every_hook_off() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    let off = r#"{"disableAllHooks":true}"#;
    std::fs::write(project.join(".claude/settings.json"), off).unwrap();
    let mut sources = Sources {
        home: dir.path().into(),
        cwd: project.clone(),
        own: RuleList::default(),
        claude: true,
        extra: Vec::new(),
        trust_project: false,
    };
    assert_eq!(crate::hooks_disabled(&sources), None);
    let extra = dir.path().join("extra.json");
    std::fs::write(&extra, off).unwrap();
    sources.extra = vec![extra.clone()];
    assert_eq!(crate::hooks_disabled(&sources), Some(extra));
}
