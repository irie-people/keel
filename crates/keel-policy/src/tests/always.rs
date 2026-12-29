//! "Always", session rules, hidden tools, hooks and closed files.

use super::*;
use keel_core::hooks::HooksConfig;
use regex::Regex;

/// A home with a project in it, outside every temp folder.
struct Disk {
    _dir: tempfile::TempDir,
    home: PathBuf,
    c: Case,
}

fn disk(deny: &[&str], ask: &[&str]) -> Disk {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/policy-test");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(&base).unwrap();
    let home = dir.path().canonicalize().unwrap();
    let cwd = home.join("project");
    std::fs::create_dir_all(cwd.join("src")).unwrap();
    std::fs::create_dir_all(home.join("notes")).unwrap();
    let mut c = case(deny, ask, &[]);
    c.policy = RulePolicy::new(c.policy.rules, home.clone()).in_dir(cwd.clone());
    c.cwd = cwd;
    Disk { _dir: dir, home, c }
}

impl Case {
    fn ask(&self, tool: &str, input: &Value) -> (Option<String>, Decision) {
        let access = match tool {
            "Bash" => AccessKind::Execute,
            "Edit" | "Write" => AccessKind::Write,
            "Read" | "Grep" => AccessKind::Read,
            _ => AccessKind::Execute,
        };
        let paths: Vec<PathBuf> = ["file_path", "path"]
            .iter()
            .filter_map(|k| input.get(k).and_then(Value::as_str))
            .map(|p| keel_core::util::absolute(&self.cwd, p))
            .collect();
        let call = PolicyCall {
            tool,
            input,
            access,
            paths: &paths,
            cwd: &self.cwd,
            mode: Asks,
            contained: false,
        };
        (self.policy.suggest(&call), self.policy.evaluate(&call))
    }

    fn suggests(&self, tool: &str, input: Value) -> Option<String> {
        self.ask(tool, &input).0
    }

    fn offered(&self, command: &str) -> Option<String> {
        self.suggests("Bash", json!({ "command": command }))
    }
}

fn bash(command: &str) -> (&'static str, Value) {
    ("Bash", json!({ "command": command }))
}

fn file(tool: &'static str, path: &str) -> (&'static str, Value) {
    (tool, json!({ "file_path": path }))
}

#[test]
fn what_is_offered_for_a_command() {
    let d = disk(&[], &[]);
    for (command, rule) in [
        ("cargo test -p x", "Bash(cargo test:*)"),
        ("ls -la", "Bash(ls:*)"),
        ("mytool --fast", "Bash(mytool --fast)"),
        ("npm run build", "Bash(npm run build)"),
        ("gh pr view 4", "Bash(gh pr view:*)"),
        ("git stash drop", "Bash(git stash drop)"),
        (
            "cd src && cargo build 2>&1 | tail -5",
            "Bash(cargo build:*)",
        ),
        ("python3 script.py", "Bash(python3 script.py)"),
        ("git -C sub push", "Bash(git -C sub push)"),
        ("go run ./cmd", "Bash(go run ./cmd)"),
        ("find . -delete", "Bash(find . -delete)"),
        ("make", "Bash(make)"),
    ] {
        assert_eq!(d.c.offered(command).as_deref(), Some(rule), "{command}");
    }
    for command in [
        "",
        "echo $(rm x)",
        "cargo test && rm -rf x",
        "cargo test > out.txt",
        "sudo cargo test",
        "env rm x",
        "xargs rm",
        "nohup cargo test",
        "time cargo test",
        "nice -n 5 cargo test",
        "FOO=1 cargo test",
        "./cargo test",
        "bash -c 'rm x'",
        "eval rm x",
        "python -c 'import os'",
        "python -c print(1)*2",
        "node -v",
        "rm x > /dev/null; ls; touch y",
    ] {
        assert_eq!(d.c.offered(command), None, "{command}");
    }
    let long = format!("mytool {}", "x".repeat(200));
    assert_eq!(d.c.offered(&long), None);
}

/// The law: what is offered, once added, allows the call it was offered for,
/// and not the ones beside it.
#[test]
fn an_accepted_offer_allows_its_call_and_no_more() {
    type Call = (&'static str, Value);
    let home_file = |d: &Disk, name: &str| d.home.join(name).to_string_lossy().into_owned();
    let d = disk(&[], &[]);
    let rows: Vec<(Call, Vec<Call>)> = vec![
        (
            bash("cargo test"),
            vec![
                bash("cargo publish"),
                bash("cargo test && rm -rf x"),
                bash("rm x"),
                bash("sudo cargo test"),
                bash("PATH=. cargo test"),
                bash("PATH=.; cargo test"),
                bash("./cargo test"),
                bash("echo x | xargs cargo test"),
                bash("cargo test > out"),
            ],
        ),
        (
            bash("git commit -m x"),
            vec![bash("git push"), bash("git -c a=b commit")],
        ),
        (bash("git status"), vec![bash("git push")]),
        (
            bash("python3 a.py"),
            vec![bash("python3 b.py"), bash("python3 a.py --force")],
        ),
        (bash("npm run lint"), vec![bash("npm run deploy")]),
        (
            file("Edit", "src/a.rs"),
            vec![
                file("Edit", "Cargo.toml"),
                file("Write", &home_file(&d, ".zshrc")),
                file("Edit", "src/../../notes/x"),
            ],
        ),
        (
            file("Write", &home_file(&d, "todo.md")),
            vec![file("Write", &home_file(&d, ".zshrc"))],
        ),
        (
            file("Read", &home_file(&d, "notes/a.md")),
            vec![file("Edit", &home_file(&d, "notes/a.md"))],
        ),
        (
            ("WebFetch", json!({"url": "https://Docs.example.com/a"})),
            vec![("WebFetch", json!({"url": "https://example.org/"}))],
        ),
        (
            ("mcp__tracker__create", json!({})),
            vec![("mcp__tracker__delete", json!({}))],
        ),
    ];
    for ((tool, input), others) in rows {
        // A fresh policy for each row, on the same disk.
        let c = Case {
            policy: RulePolicy::new(Rules::default(), d.home.clone()).in_dir(d.c.cwd.clone()),
            cwd: d.c.cwd.clone(),
        };
        let (rule, _) = c.ask(tool, &input);
        let rule = rule.unwrap_or_else(|| panic!("nothing offered for {tool} {input}"));
        Rule::parse(
            &rule,
            &Bases {
                home: d.home.clone(),
                root: c.cwd.clone(),
                cwd: c.cwd.clone(),
            },
        )
        .unwrap();
        c.policy.allow_for_session(&rule).unwrap();
        assert_eq!(c.ask(tool, &input).1, Decision::Allow, "{rule}");
        for (tool, input) in others {
            // Reads run unasked in the default mode, so only writes and
            // commands can show that a rule stays narrow.
            if tool != "Read" {
                assert_eq!(c.ask(tool, &input).1, Decision::Ask, "{rule}: {input}");
            }
        }
    }
}

#[test]
fn a_folder_rule_is_written_from_the_root() {
    let d = disk(&[], &[]);
    let src = d.c.cwd.join("src");
    let expected = format!("Edit(//{}/**)", &src.to_string_lossy()[1..]);
    let got = d.c.suggests("Write", json!({"file_path": "src/a.rs"}));
    assert_eq!(got, Some(expected));
    // A read inside the project needs no rule.
    assert_eq!(d.c.suggests("Read", json!({"file_path": "src/a.rs"})), None);
}

#[cfg(unix)]
#[test]
fn a_link_does_not_carry_a_session_rule_outside() {
    let d = disk(&[], &[]);
    std::os::unix::fs::symlink(d.home.join("notes"), d.c.cwd.join("src/out")).unwrap();
    d.c.policy.allow_for_session("Edit(src/**)").unwrap();
    let edit = |path| d.c.ask("Edit", &json!({ "file_path": path })).1;
    assert_eq!(edit("src/a.rs"), Decision::Allow);
    assert_eq!(edit("src/out/a.md"), Decision::Ask);
}

#[test]
fn deny_and_ask_rules_win_over_the_session() {
    let c = case(&["Bash(git push:*)"], &["Bash(git commit:*)"], &[]);
    assert_eq!(c.offered("git push"), None);
    assert_eq!(c.offered("git commit -m x"), None);
    c.policy.allow_for_session("Bash").unwrap();
    assert!(denied(&c.bash("git push", Asks)));
    assert_eq!(c.bash("git commit", Asks), Decision::Ask);
    assert_eq!(c.bash("sudo make", Asks), Decision::Allow);
    assert!(denied(&c.bash("make", Plan)));
}

#[test]
fn session_rules_are_listed_once_and_a_bad_one_is_an_error() {
    let c = case(&[], &[], &["Bash(make:*)"]);
    assert!(c.policy.session_rules().is_empty());
    c.policy.allow_for_session("Bash(ls:*)").unwrap();
    c.policy.allow_for_session("Bash(ls:*)").unwrap();
    c.policy.allow_for_session("Bash(cargo test:*)").unwrap();
    assert_eq!(
        c.policy.session_rules(),
        ["Bash(ls:*)", "Bash(cargo test:*)"]
    );
    let why = c.policy.allow_for_session("Bash(ls").unwrap_err();
    assert!(why.contains("bracket"), "{why}");
    assert_eq!(c.policy.session_rules().len(), 2);
    // A line may be covered by a written rule and a session rule together.
    assert_eq!(c.bash("make && cargo test", Asks), Decision::Allow);
}

#[test]
fn only_a_rule_for_the_whole_tool_hides_it() {
    let c = case(
        &[
            "Bash(rm:*)",
            "Read",
            "WebSearch",
            "mcp__github",
            "mcp__db__drop",
            "Edit(~/x/**)",
        ],
        &["Task"],
        &[],
    );
    for tool in [
        "Read",
        "Grep",
        "Glob",
        "LS",
        "WebSearch",
        "mcp__github__create",
        "mcp__db__drop",
    ] {
        assert!(c.policy.hides(tool), "{tool}");
    }
    for tool in [
        "Bash",
        "Edit",
        "Write",
        "Task",
        "mcp__db__query",
        "mcp__githubby__x",
    ] {
        assert!(!c.policy.hides(tool), "{tool}");
    }
}

#[test]
fn files_that_grant_power_are_closed() {
    let d = disk(&[], &[]);
    let extra = d.home.join("notes/session.json");
    let config = keel_core::util::keel_config_dir().join("config.toml");
    let mut c = d.c;
    c.policy = c.policy.closing(vec![extra.clone(), "mcp.json".into()]);
    let closed = [
        ".claude/settings.json".to_string(),
        ".Keel/config.toml".to_string(),
        ".git/hooks/pre-commit".to_string(),
        ".git/config".to_string(),
        "mcp.json".to_string(),
        extra.to_string_lossy().into_owned(),
        config.to_string_lossy().into_owned(),
    ];
    let sources: Vec<Regex> = c
        .policy
        .unwritable()
        .iter()
        .map(|s| Regex::new(&format!("(?i){s}")).unwrap())
        .collect();
    // A rule of the user's own does not open them either.
    c.policy.allow_for_session("Edit").unwrap();
    for path in &closed {
        let full = keel_core::util::absolute(&c.cwd, path);
        assert!(
            sources.iter().any(|r| r.is_match(&full.to_string_lossy())),
            "{path}"
        );
        let input = json!({ "file_path": path });
        for mode in [Asks, AcceptEdits, Auto] {
            let got = c.call("Write", input.clone(), mode, true);
            assert_eq!(got, Decision::Ask, "{path} {mode}");
        }
        let got = c.call("Edit", input.clone(), BypassPermissions, false);
        assert_eq!(got, Decision::Allow, "{path}");
        assert!(denied(&c.call("Write", input.clone(), Plan, false)));
        assert_eq!(c.suggests("Write", input), None, "{path}");
    }
    let open = json!({ "file_path": "notes.md" });
    assert_eq!(c.call("Write", open, AcceptEdits, false), Decision::Allow);
}

#[test]
fn a_session_rule_for_a_command_stops_at_a_file_that_grants() {
    let d = disk(&[], &[]);
    d.c.policy.allow_for_session("Bash(cp:*)").unwrap();
    assert_eq!(d.c.bash("cp a b", Asks), Decision::Allow);
    for command in ["cp a .claude/settings.json", "cp a .git/hooks/pre-commit"] {
        assert_eq!(d.c.bash(command, Asks), Decision::Ask, "{command}");
    }
}

fn hook(command: &str) -> String {
    format!(r#""hooks":{{"Stop":[{{"hooks":[{{"type":"command","command":"{command}"}}]}}]}}"#)
}

fn commands(config: &HooksConfig) -> Vec<&str> {
    config
        .get("Stop")
        .into_iter()
        .flatten()
        .flat_map(|g| &g.hooks)
        .map(|h| h.command.as_str())
        .collect()
}

#[test]
fn hooks_are_read_from_the_files_the_rules_come_from() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let project = home.join("project");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    let user = home.join(".claude/settings.json");
    let theirs = project.join(".claude/settings.json");
    let extra = home.join("extra.json");
    let write = |path: &Path, body: &str| std::fs::write(path, format!("{{{body}}}")).unwrap();
    write(&user, &hook("user"));
    write(&theirs, &hook("project"));
    write(&extra, &hook("extra"));
    let mut sources = Sources {
        home: home.clone(),
        cwd: project.clone(),
        own: RuleList::default(),
        claude: true,
        extra: vec![extra.clone(), home.join("not-there.json")],
        trust_project: false,
    };
    let (config, notes) = load_hooks(&sources);
    assert_eq!(commands(&config), ["user", "extra"]);
    assert_eq!(notes.len(), 1);
    assert!(notes[0].contains("has hooks (1)"), "{notes:?}");

    sources.trust_project = true;
    let (config, notes) = load_hooks(&sources);
    assert_eq!(commands(&config), ["user", "project", "extra"]);
    assert!(notes.is_empty(), "{notes:?}");

    // Claude Code's files left out, the extra ones still count.
    sources.claude = false;
    assert_eq!(commands(&load_hooks(&sources).0), ["extra"]);
    sources.claude = true;

    for bad in [r#""hooks":["x"]"#, "not json"] {
        write(&theirs, bad);
        let (config, notes) = load_hooks(&sources);
        assert_eq!(commands(&config), ["user", "extra"], "{bad}");
        assert_eq!(notes.len(), 1, "{bad}");
        assert!(notes[0].contains("project"), "{notes:?}");
    }

    write(&theirs, r#""disableAllHooks":true"#);
    sources.trust_project = false;
    assert_eq!(commands(&load_hooks(&sources).0), ["user", "extra"]);
    sources.trust_project = true;
    let (config, notes) = load_hooks(&sources);
    assert!(config.is_empty());
    assert_eq!(notes.len(), 1);
}
