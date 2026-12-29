//! Calls that look like ones already allowed and are not.

use crate::{
    Bases, Fit, RuleList, RulePolicy, Sources, fit, load, load_hooks, project_root, real_path,
};
use keel_core::permission::{Decision, PermissionMode, PermissionPolicy, PolicyCall};
use keel_core::tool::AccessKind;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const HOME: &str = "/home/alice";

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

fn cwd() -> PathBuf {
    PathBuf::from(HOME).join("project")
}

fn with<T>(
    tool: &str,
    input: Value,
    access: AccessKind,
    mode: PermissionMode,
    f: impl FnOnce(&PolicyCall<'_>) -> T,
) -> T {
    let paths: Vec<PathBuf> = input
        .get("file_path")
        .and_then(Value::as_str)
        .map(|p| keel_core::util::absolute(&cwd(), p))
        .into_iter()
        .collect();
    f(&PolicyCall {
        tool,
        input: &input,
        access,
        paths: &paths,
        cwd: &cwd(),
        mode,
        contained: false,
    })
}

fn bash(p: &RulePolicy, command: &str, mode: PermissionMode) -> Decision {
    let input = json!({ "command": command });
    with("Bash", input, AccessKind::Execute, mode, |c| p.evaluate(c))
}

fn offer(p: &RulePolicy, command: &str) -> Option<String> {
    let input = json!({ "command": command });
    let mode = PermissionMode::Default;
    with("Bash", input, AccessKind::Execute, mode, |c| p.suggest(c))
}

/// Accept what is offered for `first`; the commands of `others` that then run
/// unasked.
fn slips(first: &str, others: &[&str]) -> Vec<String> {
    let p = policy(&[]);
    let Some(rule) = offer(&p, first) else {
        return Vec::new();
    };
    p.allow_for_session(&rule).unwrap();
    others
        .iter()
        .filter(|c| bash(&p, c, PermissionMode::Default) == Decision::Allow)
        .map(|c| format!("{first:?} offered {rule}, which allows {c:?}"))
        .collect()
}

#[test]
fn a_command_that_changes_things_is_not_taken_for_a_read() {
    let p = policy(&[]);
    let mut wrong = Vec::new();
    for command in [
        // The project's own `ls` runs: a setting on its own is no read.
        "PATH=./bin; ls",
        "printf -v PATH ./bin; ls",
        "X=-delete; find . $X",
        // The shell expands the braces to -delete.
        "find . -dele{te,te}",
        // The second name is the file uniq writes.
        "uniq in.txt out.txt",
        "sort -uo out.txt in.txt",
        // `<>` opens for writing too.
        "echo x 1<>out.txt",
        // Neither ends a word for the shell, so `#` starts no comment there.
        "ls x\u{a0}#; rm -rf src",
        "ls x\u{c}#; rm -rf src",
    ] {
        for mode in [PermissionMode::Default, PermissionMode::Plan] {
            if bash(&p, command, mode) == Decision::Allow {
                wrong.push(format!("{command:?} in {mode}"));
            }
        }
    }
    assert!(wrong.is_empty(), "ran unasked: {wrong:#?}");
}

#[test]
fn a_deny_rule_sees_a_command_behind_a_false_comment() {
    let p = policy(&["Bash(rm:*)"]);
    let mode = PermissionMode::BypassPermissions;
    let got = bash(&p, "ls x\u{a0}#; rm -rf src", mode);
    assert!(matches!(got, Decision::Deny { .. }), "{got:?}");
}

#[test]
fn always_on_an_interpreter_that_reads_its_input_is_not_a_rule_for_any_script() {
    let mut wrong = slips("cat a.sh | sh", &["echo 'rm -rf src' | sh"]);
    wrong.extend(slips(
        "cat a.py | python3 -",
        &["echo 'import shutil' | python3 -"],
    ));
    wrong.extend(slips("python3 < a.py", &["python3 < b.py"]));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_prefix_offer_does_not_reach_another_act() {
    let mut wrong = Vec::new();
    for (first, others) in [
        ("npm run-script lint", &["npm run-script deploy"][..]),
        (
            "docker container ls",
            &["docker container run -v /:/host alpine rm -rf /host/x"],
        ),
        ("mvn test", &["mvn test deploy"]),
        ("make test", &["make test deploy"]),
        ("just lint", &["just lint deploy"]),
        ("go test ./...", &["go test -exec ./evil ./..."]),
        ("git fetch", &["git fetch --upload-pack=./evil ."]),
        ("mise x -- ls", &["mise x -- rm -rf src"]),
        // Programs that run what they are given and are not in RUNNERS.
        ("gxargs echo", &["echo src | gxargs rm -rf"]),
        ("busybox ls", &["busybox rm -rf src"]),
        ("pipenv run lint", &["pipenv run rm -rf src"]),
        ("vim a.txt", &["vim -c '!rm -rf src'"]),
        ("tmux ls", &["tmux new -d 'rm -rf src'"]),
        // `>` is refused an offer; tee writes the same files.
        ("echo x | tee log", &["echo x | tee /home/alice/.zshrc"]),
        (
            "curl https://example.com",
            &["curl -o /home/alice/.zshrc https://example.org"],
        ),
    ] {
        wrong.extend(slips(first, others));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_session_rule_stays_with_the_program_and_folder_it_was_given_for() {
    let mut wrong = slips(
        "cargo test",
        // The first resets PATH without a `NAME=value` the rules look for.
        &["printf -v PATH ./bin; cargo test"],
    );
    wrong.extend(slips("python3 a.py", &["cd /tmp/other && python3 a.py"]));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_session_rule_does_not_reach_a_granting_file_by_another_spelling() {
    let p = policy(&[]);
    p.allow_for_session("Bash(cp:*)").unwrap();
    let mut wrong = Vec::new();
    for command in [
        "cp a.json .claud?/settings.json",
        "cp a.json .{claude,x}/settings.json",
        "cp -t.claude settings.json",
    ] {
        if bash(&p, command, PermissionMode::Default) == Decision::Allow {
            wrong.push(command);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_deny_rule_with_a_wildcard_in_the_tool_name_holds() {
    let mode = PermissionMode::BypassPermissions;
    let mut wrong = Vec::new();
    for rule in ["mcp__github__create_*", "mcp__git*", "mcp__*", "*"] {
        let p = policy(&[rule]);
        let tool = "mcp__github__create_issue";
        let got = with(tool, json!({}), AccessKind::Execute, mode, |c| {
            p.evaluate(c)
        });
        if got == Decision::Allow {
            wrong.push(rule);
        }
    }
    assert!(wrong.is_empty(), "accepted, and refuse nothing: {wrong:?}");
}

#[test]
fn git_config_and_hooks_of_a_submodule_are_closed_too() {
    let p = policy(&[]);
    let mut wrong = Vec::new();
    for path in [
        ".git/modules/sub/config",
        ".git/modules/sub/hooks/post-checkout",
        // In a worktree or submodule `.git` is a file that names the folder.
        ".git",
    ] {
        let input = json!({ "file_path": path });
        let mode = PermissionMode::AcceptEdits;
        let got = with("Write", input, AccessKind::Write, mode, |c| p.evaluate(c));
        if got == Decision::Allow {
            wrong.push(path);
        }
    }
    assert!(wrong.is_empty(), "written unasked: {wrong:?}");
}

#[test]
fn a_prefix_is_offered_only_for_the_listed_commands() {
    let p = policy(&[]);
    for (command, rule) in [
        ("cargo test -p x", Some("Bash(cargo test:*)")),
        ("git stash list", Some("Bash(git stash list:*)")),
        ("rm x", Some("Bash(rm x)")),
        ("git push", Some("Bash(git push)")),
        ("npm run build", Some("Bash(npm run build)")),
        ("cargo publish", Some("Bash(cargo publish)")),
        ("bash run.sh", Some("Bash(bash run.sh)")),
        ("python3 - a.py", None),
        ("python3", None),
        ("echo x | psql", None),
        ("psql < dump.sql", None),
        ("rm *.log", None),
    ] {
        assert_eq!(offer(&p, command).as_deref(), rule, "{command}");
    }
}

#[test]
fn an_exact_session_rule_takes_nothing_from_a_pipe() {
    let p = policy(&[]);
    p.allow_for_session("Bash(psql)").unwrap();
    p.allow_for_session("Bash(cargo test:*)").unwrap();
    let mode = PermissionMode::Default;
    assert_eq!(bash(&p, "psql", mode), Decision::Allow);
    for command in ["echo x | psql", "psql < a.sql", "echo x | sh -c psql"] {
        assert_eq!(bash(&p, command, mode), Decision::Ask, "{command}");
    }
    assert_eq!(bash(&p, "echo x | cargo test", mode), Decision::Allow);
    assert_eq!(bash(&p, "true || psql", mode), Decision::Allow);
    assert_eq!(bash(&p, "cd src && psql", mode), Decision::Allow);
    for command in ["cd .. && psql", "cd && psql", "cd $X && psql"] {
        assert_eq!(bash(&p, command, mode), Decision::Ask, "{command}");
    }
}

#[test]
fn a_session_rule_does_not_reach_above_a_closed_file() {
    let p = policy(&[]).closing(vec!["conf/mcp.json".into()]);
    p.allow_for_session("Bash(cp:*)").unwrap();
    let mode = PermissionMode::Default;
    assert_eq!(bash(&p, "cp -r a b", mode), Decision::Allow);
    for command in [
        "cp -r x conf",
        "cp -r x /home/alice",
        "cp -rtconf x",
        "cd conf && cp ../x mcp.json",
    ] {
        assert_eq!(bash(&p, command, mode), Decision::Ask, "{command}");
    }
}

#[test]
fn readers_stay_readers() {
    let p = policy(&[]);
    for command in [
        "find . -name '*.rs'",
        "uniq -c in.txt",
        "uniq -f 1 in.txt",
        "sort -u in.txt | uniq",
        "printf '%s' \"$HOME\"",
        "[ -f a ] && git log --oneline HEAD~1..HEAD",
        "git diff --exit-code",
        "ls *.rs",
    ] {
        let got = bash(&p, command, PermissionMode::Plan);
        assert_eq!(got, Decision::Allow, "{command}");
    }
}

#[test]
fn a_wildcard_in_a_tool_name_allows_only_one_servers_tools() {
    let rules = load(&Sources {
        home: HOME.into(),
        cwd: cwd(),
        own: RuleList {
            allow: ["*", "mcp__*", "mcp__git*", "B*", "mcp__github__*"]
                .map(String::from)
                .to_vec(),
            ..RuleList::default()
        },
        claude: false,
        extra: Vec::new(),
        trust_project: false,
    })
    .unwrap();
    assert_eq!(rules.allow.len(), 1);
    assert_eq!(rules.notes.len(), 4);
    let p = RulePolicy::new(rules, HOME.into()).in_dir(cwd());
    let ask = |tool| {
        with(
            tool,
            json!({}),
            AccessKind::Execute,
            PermissionMode::Default,
            |c| p.evaluate(c),
        )
    };
    assert_eq!(ask("mcp__github__create"), Decision::Allow);
    assert_eq!(ask("mcp__gitlab__create"), Decision::Ask);
    assert!(p.allow_for_session("*").is_err());
}

#[test]
fn a_url_without_a_host_is_offered_nothing() {
    let p = policy(&[]);
    let input = json!({"url": "file:///x"});
    let mode = PermissionMode::Default;
    let got = with("WebFetch", input, AccessKind::Execute, mode, |c| {
        p.suggest(c)
    });
    assert_eq!(got, None);
}

#[test]
fn a_rule_fits_all_part_or_none_of_a_call() {
    let bases = Bases {
        home: HOME.into(),
        root: cwd(),
        cwd: cwd(),
    };
    let of = |rule: &str, tool: &str, input: Value| {
        let mode = PermissionMode::Default;
        with(tool, input, AccessKind::Execute, mode, |c| {
            fit(rule, c, &bases).unwrap()
        })
    };
    let line = |rule: &str, command: &str| of(rule, "Bash", json!({ "command": command }));
    assert_eq!(line("Bash(git:*)", "git add ."), Fit::Whole);
    assert_eq!(line("Bash(git:*)", "git add . && git commit"), Fit::Part);
    assert_eq!(line("Bash(git:*)", "git add . > log"), Fit::Part);
    assert_eq!(line("Bash(git:*)", "cargo test && git push"), Fit::Part);
    assert_eq!(line("Bash(git:*)", "cargo test"), Fit::No);
    assert_eq!(line("Bash(git:*)", "echo $(date)"), Fit::Part);
    assert_eq!(line("Bash(git:*)", ""), Fit::No);
    assert_eq!(line("Bash", "echo $(date)"), Fit::Whole);
    assert_eq!(line("Edit", "ls"), Fit::No);
    let file = |rule: &str, tool: &str| of(rule, tool, json!({"file_path": "src/a.rs"}));
    assert_eq!(file("Edit(src/**)", "Write"), Fit::Whole);
    assert_eq!(file("Edit(docs/**)", "Write"), Fit::No);
    assert_eq!(file("Edit", "Write"), Fit::Whole);
    assert_eq!(file("Bash(ls:*)", "Write"), Fit::No);

    let paths = [cwd().join("src/a.rs"), cwd().join("b.rs")];
    let input = json!({});
    let call = PolicyCall {
        tool: "ApplyPatch",
        input: &input,
        access: AccessKind::Write,
        paths: &paths,
        cwd: &cwd(),
        mode: PermissionMode::Default,
        contained: false,
    };
    assert_eq!(fit("Edit(src/**)", &call, &bases), Ok(Fit::Part));
    assert!(fit("Edit(x", &call, &bases).is_err());
}

#[test]
fn one_bad_hook_group_drops_only_itself() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("extra.json");
    std::fs::write(
        &file,
        r#"{"hooks":{"Stop":[
            {"hooks":[{"type":"command","command":"a","timeout":1.5}]},
            {"hooks":[{"type":"command","command":"guard"}]}
        ],"SessionEnd":7}}"#,
    )
    .unwrap();
    let (config, notes) = load_hooks(&Sources {
        home: dir.path().into(),
        cwd: dir.path().into(),
        own: RuleList::default(),
        claude: false,
        extra: vec![file],
        trust_project: false,
    });
    assert_eq!(config["Stop"].len(), 1);
    assert_eq!(config["Stop"][0].hooks[0].command, "guard");
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(
        notes.iter().any(|n| n.contains("hooks.Stop[0]")),
        "{notes:?}"
    );
}

#[test]
fn the_project_folder_may_lie_above_the_working_one() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let inner: &Path = &home.join("w/app");
    std::fs::create_dir_all(inner).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    assert_eq!(project_root(inner, &home), None);
    std::fs::create_dir_all(home.join("w/.claude")).unwrap();
    assert_eq!(project_root(inner, &home), Some(home.join("w")));
}

#[cfg(unix)]
#[test]
fn paths_are_followed_as_the_trust_check_follows_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("far/inner")).unwrap();
    std::fs::create_dir_all(root.join("near")).unwrap();
    std::os::unix::fs::symlink(root.join("far/inner"), root.join("near/link")).unwrap();
    for (path, leads) in [
        ("near/link", "far/inner"),
        // The parent of what the link points at, not of the link.
        ("near/link/..", "far"),
        ("near/link/../new/x", "far/new/x"),
        ("near/missing/deeper", "near/missing/deeper"),
        ("near/missing/../link", "far/inner"),
    ] {
        let path = root.join(path);
        assert_eq!(real_path(&path), root.join(leads), "{}", path.display());
        assert_eq!(real_path(&path), keel_core::util::real(&path));
    }
}

#[cfg(unix)]
#[test]
fn a_link_and_dots_do_not_lead_a_session_rule_outside() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let project = home.join("project");
    std::fs::create_dir_all(home.join("far/inner")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::os::unix::fs::symlink(home.join("far/inner"), project.join("link")).unwrap();
    let p = RulePolicy::new(crate::Rules::default(), home).in_dir(project.clone());
    p.allow_for_session("Bash(python3 a.py)").unwrap();
    let decide = |command: &str| {
        let input = json!({ "command": command });
        p.evaluate(&PolicyCall {
            tool: "Bash",
            input: &input,
            access: AccessKind::Execute,
            paths: &[],
            cwd: &project,
            mode: PermissionMode::Default,
            contained: false,
        })
    };
    assert_eq!(decide("python3 a.py"), Decision::Allow);
    assert_eq!(decide("cd link/.. && python3 a.py"), Decision::Ask);
}
