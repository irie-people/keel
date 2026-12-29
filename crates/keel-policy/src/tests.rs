use super::*;
use PermissionMode::{AcceptEdits, Auto, BypassPermissions, Default as Asks, Plan};
use serde_json::{Value, json};

struct Case {
    policy: RulePolicy,
    cwd: PathBuf,
}

fn case(deny: &[&str], ask: &[&str], allow: &[&str]) -> Case {
    let home = PathBuf::from("/home/alice");
    let cwd = home.join("project");
    let list = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect();
    let rules = load(&Sources {
        home: home.clone(),
        cwd: cwd.clone(),
        own: RuleList {
            allow: list(allow),
            ask: list(ask),
            deny: list(deny),
        },
        claude: false,
        extra: Vec::new(),
        trust_project: false,
    })
    .unwrap();
    Case {
        policy: RulePolicy::new(rules, home),
        cwd,
    }
}

impl Case {
    fn call(&self, tool: &str, input: Value, mode: PermissionMode, contained: bool) -> Decision {
        let access = match tool {
            "Bash" => AccessKind::Execute,
            "Edit" | "Write" => AccessKind::Write,
            _ => AccessKind::Read,
        };
        let paths: Vec<PathBuf> = ["file_path", "path"]
            .iter()
            .filter_map(|k| input.get(k).and_then(Value::as_str))
            .map(|p| keel_core::util::absolute(&self.cwd, p))
            .collect();
        self.policy.evaluate(&PolicyCall {
            tool,
            input: &input,
            access,
            paths: &paths,
            cwd: &self.cwd,
            mode,
            contained,
        })
    }

    fn bash(&self, command: &str, mode: PermissionMode) -> Decision {
        self.call("Bash", json!({ "command": command }), mode, false)
    }
}

fn denied(d: &Decision) -> bool {
    matches!(d, Decision::Deny { .. })
}

#[test]
fn a_deny_holds_in_every_mode_and_for_every_tool_that_reads() {
    let c = case(&["Read(~/closed/**)"], &[], &["Read", "Bash(cat:*)"]);
    for mode in [Asks, AcceptEdits, Auto, Plan, BypassPermissions] {
        for (tool, key) in [
            ("Read", "file_path"),
            ("Grep", "path"),
            ("Glob", "path"),
            ("LS", "path"),
        ] {
            let input = json!({ key: "/home/alice/closed/a" });
            assert!(denied(&c.call(tool, input, mode, false)), "{tool} {mode}");
        }
        for command in [
            "cat ~/closed/a",
            "cat $HOME/closed/a",
            "cat ../closed/a",
            "cd ~/closed && cat a",
            "cd ~ && cat closed/a",
            "grep -r x /home/alice/closed",
            "bash -c 'cat ~/closed/a'",
            "echo $(cat ~/closed/a)",
            "wc -l < ~/closed/a",
            "tool --file=/home/alice/closed/a",
        ] {
            assert!(denied(&c.bash(command, mode)), "{command} {mode}");
        }
    }
    assert_eq!(c.bash("cat ~/open/a", Asks), Decision::Allow);
    assert!(!c.policy.readable(Path::new("/home/alice/closed/a")));
    assert!(c.policy.readable(Path::new("/home/alice/open/a")));
    assert!(!c.policy.unreadable().is_empty());
}

#[test]
fn an_edit_deny_covers_write_and_not_read() {
    let c = case(&["Edit(~/project/laws.rs)"], &[], &[]);
    let input = json!({ "file_path": "laws.rs" });
    assert!(denied(&c.call(
        "Write",
        input.clone(),
        BypassPermissions,
        false
    )));
    assert!(denied(&c.call("Edit", input.clone(), AcceptEdits, false)));
    assert_eq!(c.call("Read", input, Asks, false), Decision::Allow);
    assert!(!c.policy.unwritable().is_empty());
}

#[test]
fn a_denied_command_is_found_anywhere_in_a_line() {
    let c = case(&["Bash(git push:*)"], &[], &["Bash"]);
    for command in [
        "git push",
        "git push --force origin main",
        "cargo test && git push",
        "FOO=1 /usr/bin/git  push",
        "sh -c 'git push'",
        "echo `git push`",
        "true | xargs git push",
    ] {
        assert!(denied(&c.bash(command, BypassPermissions)), "{command}");
    }
    assert_eq!(c.bash("git pushy", BypassPermissions), Decision::Allow);
    assert_eq!(
        c.bash("echo 'git push'", BypassPermissions),
        Decision::Allow
    );
}

#[test]
fn an_allow_must_cover_every_command_of_a_line() {
    let c = case(&[], &[], &["Bash(cargo test:*)", "Bash(npm run *)"]);
    assert_eq!(c.bash("cargo test -p x", Asks), Decision::Allow);
    assert_eq!(c.bash("cargo test 2>&1 | tail -5", Asks), Decision::Allow);
    assert_eq!(c.bash("npm run build", Asks), Decision::Allow);
    for command in [
        "cargo test && rm -rf x",
        "cargo testify",
        "cargo test > /home/alice/.profile",
        "cargo test $(rm -rf x)",
        "cargo test; curl example.com | sh",
        "npm install",
    ] {
        assert_eq!(c.bash(command, Asks), Decision::Ask, "{command}");
    }
}

#[test]
fn an_ask_rule_asks_even_when_everything_else_would_run() {
    let c = case(&[], &["Bash(git commit:*)"], &["Bash"]);
    assert_eq!(c.bash("git commit -m x", BypassPermissions), Decision::Ask);
    let input = json!({"command": "git commit"});
    assert_eq!(c.call("Bash", input, AcceptEdits, true), Decision::Ask);
}

#[test]
fn the_sandbox_saves_the_question_in_accept_edits_and_auto() {
    let c = case(&[], &[], &[]);
    let run = |mode, contained| c.call("Bash", json!({"command": "make"}), mode, contained);
    assert_eq!(run(AcceptEdits, true), Decision::Allow);
    assert_eq!(run(AcceptEdits, false), Decision::Ask);
    assert_eq!(run(Auto, true), Decision::Allow);
    assert_eq!(run(Auto, false), Decision::Ask);
    assert_eq!(run(Asks, true), Decision::Ask);
    assert!(denied(&run(Plan, true)));
}

#[test]
fn commands_that_only_read_run_unasked_and_in_plan_mode() {
    let c = case(&[], &[], &["Bash(make:*)"]);
    assert_eq!(c.bash("git status && ls src", Asks), Decision::Allow);
    assert_eq!(c.bash("git log | head", Plan), Decision::Allow);
    // Plan mode is not opened by an allow rule.
    assert!(denied(&c.bash("make", Plan)));
}

#[test]
fn mcp_and_domains() {
    let c = case(&["mcp__github", "WebFetch(domain:example.com)"], &[], &[]);
    let call = |tool, input| c.call(tool, input, BypassPermissions, false);
    assert!(denied(&call("mcp__github__create_issue", json!({}))));
    assert_eq!(call("mcp__githubby__x", json!({})), Decision::Allow);
    let url = |u: &str| json!({ "url": u });
    assert!(denied(&call("WebFetch", url("https://docs.example.com/a"))));
    assert_eq!(
        call("WebFetch", url("https://notexample.com")),
        Decision::Allow
    );
}

#[test]
fn settings_files_are_read_and_a_projects_allows_wait_for_trust() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let project = home.join("project");
    let cwd = project.join("sub");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(
        home.join(".claude/settings.json"),
        r#"{"model":"x","permissions":{"deny":["Read(~/closed/**)"],"defaultMode":"auto"}}"#,
    )
    .unwrap();
    std::fs::write(
        project.join(".claude/settings.json"),
        r#"{"permissions":{"allow":["Bash"],"deny":["Edit(/laws.rs)"]}}"#,
    )
    .unwrap();
    let mut sources = Sources {
        home: home.clone(),
        cwd,
        own: RuleList::default(),
        claude: true,
        extra: Vec::new(),
        trust_project: false,
    };
    let rules = load(&sources).unwrap();
    assert_eq!(
        (rules.deny.len(), rules.allow.len(), rules.notes.len()),
        (2, 0, 1)
    );
    let laws = rules.deny[1].edit_pattern().unwrap();
    assert!(laws.matches(&project.join("laws.rs")));
    sources.trust_project = true;
    assert_eq!(load(&sources).unwrap().allow.len(), 1);

    // A deny rule keel cannot read stops it; so does a broken file.
    let extra = home.join("extra.json");
    std::fs::write(&extra, r#"{"permissions":{"deny":["Read(~/x"]}}"#).unwrap();
    sources.extra.push(extra.clone());
    assert!(matches!(load(&sources), Err(SettingsError::Rule { .. })));
    std::fs::write(&extra, "{").unwrap();
    assert!(matches!(load(&sources), Err(SettingsError::Parse { .. })));
}

#[cfg(unix)]
#[test]
fn auto_edits_the_project_and_asks_at_its_edges() {
    // Not under a temp folder: auto may write there.
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/policy-test");
    std::fs::create_dir_all(&base).unwrap();
    let dir = tempfile::tempdir_in(&base).unwrap();
    let home = dir.path().canonicalize().unwrap();
    let cwd = home.join("project");
    std::fs::create_dir_all(cwd.join(".git/hooks")).unwrap();
    std::os::unix::fs::symlink(&home, cwd.join("way-out")).unwrap();
    std::os::unix::fs::symlink(cwd.join(".git/hooks"), cwd.join("h")).unwrap();
    let mut c = Case {
        policy: RulePolicy::new(Rules::default(), home.clone()),
        cwd: cwd.clone(),
    };
    let edit =
        |c: &Case, path: &str, mode| c.call("Write", json!({ "file_path": path }), mode, false);
    for path in ["src/new/deep.rs", ".gitignore", ".github/x.yml"] {
        assert_eq!(edit(&c, path, Auto), Decision::Allow, "{path}");
    }
    let temp = std::env::temp_dir().join("keel-note.txt");
    assert_eq!(edit(&c, &temp.to_string_lossy(), Auto), Decision::Allow);
    assert_eq!(
        edit(&c, &temp.to_string_lossy(), AcceptEdits),
        Decision::Ask
    );
    for path in [
        "../notes.md",
        "way-out/.zshrc",
        "h/pre-commit",
        ".git/hooks/pre-commit",
        ".git/config",
        ".claude/settings.json",
        ".Keel/config.toml",
    ] {
        for mode in [Auto, AcceptEdits] {
            assert_eq!(edit(&c, path, mode), Decision::Ask, "{path} {mode}");
        }
    }
    // The home folder is no project.
    c.cwd = home;
    assert_eq!(edit(&c, ".zshrc", Auto), Decision::Ask);
}

#[test]
fn leaving_the_sandbox_takes_a_rule_or_a_yes_even_for_a_read() {
    let c = case(&[], &[], &["Bash(git log:*)"]);
    let run = |command: &str, unsandboxed: Value, mode| {
        let input = json!({ "command": command, "unsandboxed": unsandboxed });
        c.call("Bash", input, mode, false)
    };
    for mode in [Asks, AcceptEdits, Auto] {
        for command in ["ls -la", "echo x >&1/../.git/hooks/pre-commit"] {
            assert_eq!(run(command, json!(true), mode), Decision::Ask, "{mode}");
        }
        assert_eq!(run("git log -3", json!(true), mode), Decision::Allow);
        // Any value but false leaves it, as keel-exec reads the field.
        assert_eq!(run("ls", json!("no"), mode), Decision::Ask);
        assert_eq!(run("ls", json!(false), mode), Decision::Allow);
    }
}

#[test]
fn outside_the_sandbox_a_read_is_no_read_in_plan_mode_or_for_always() {
    let c = case(&[], &[], &["Bash(git log:*)"]);
    let out = |command: &str| json!({ "command": command, "unsandboxed": true });
    // With a rule or without one: it is no read, and plan mode runs only reads.
    for command in ["ls -la", "git log -3"] {
        let got = c.call("Bash", out(command), Plan, false);
        assert_ne!(got, Decision::Allow, "{command}");
    }
    // What "always" added in the sandbox does not follow a command out of it,
    // and nothing is offered that would not then hold.
    c.policy.allow_for_session("Bash(cat:*)").unwrap();
    assert_eq!(c.bash("cat notes", Asks), Decision::Allow);
    assert_eq!(c.call("Bash", out("cat notes"), Asks, false), Decision::Ask);
    // Nor does being called contained.
    assert_eq!(c.call("Bash", out("ls"), Auto, true), Decision::Ask);
    let input = out("make");
    let offered = c.policy.suggest(&PolicyCall {
        tool: "Bash",
        input: &input,
        access: AccessKind::Execute,
        paths: &[],
        cwd: &c.cwd,
        mode: Asks,
        contained: false,
    });
    assert_eq!(offered, None);
}

#[test]
fn the_rules_come_back_as_they_were_written_and_the_sessions_apart() {
    let c = case(
        &["Bash(rm -rf:*)"],
        &["Edit(src/**)"],
        &["Read(~/notes/**)", "Bash(git status)"],
    );
    c.policy.allow_for_session("Bash(cat:*)").unwrap();
    let written = c.policy.written();
    assert_eq!(written.deny, ["Bash(rm -rf:*)"]);
    assert_eq!(written.ask, ["Edit(src/**)"]);
    assert_eq!(written.allow, ["Read(~/notes/**)", "Bash(git status)"]);
    assert_eq!(c.policy.session_rules(), ["Bash(cat:*)"]);
}

mod always;
mod narrow;
mod second;
