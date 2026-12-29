//! What is refused, hidden or cut.

use super::*;
use keel_core::tool::PathGuard;
use std::path::Path;

#[test]
fn a_skill_with_a_problem_is_kept_from_the_model() {
    let t = Tree::new();
    let fronts = [
        // `[a] [b]` is the usual way to write a hint, and is not YAML.
        "disable-model-invocation: true\nargument-hint: [a] [b]",
        "disable-model-invocation: ture",
        "disable-model-invocation:",
        "user-invocable: maybe",
        "name: <x>",
        "a: &x 1\nb: *x",
    ];
    for (i, front) in fronts.iter().enumerate() {
        t.skill(&format!("a/skills/s{i}"), front, "x");
    }
    t.write("a/skills/late/SKILL.md", "\n---\ndescription: d\n---\nx");
    t.write("a/skills/open/SKILL.md", "---\ndescription: d\nx");
    let (catalog, notes) = t.discover(&["a"]);
    assert_eq!(catalog.skills().len(), 8);
    for skill in catalog.skills() {
        assert!(!skill.model_may_use, "{}", skill.name);
        assert!(skill.user_may_run, "{}", skill.name);
        assert!(catalog.skill(&skill.name).is_ok());
    }
    assert_eq!(notes.len(), 8, "{notes:?}");
    assert!(notes.iter().all(|n| n.contains("the model is not offered")));
}

#[test]
fn an_agent_with_a_problem_is_left_out() {
    let t = Tree::new();
    let fronts = [
        "tools: Read, Grep\ndescription: Looks: only",
        "tools:",
        "tools: 3",
        "tools: [[Read]]",
        "disallowedTools:",
        "disallowedTools: {Bash: no}",
        "maxTurns: none",
        "name: <x>",
        "a: &x 1\nb: *x",
    ];
    for (i, front) in fronts.iter().enumerate() {
        t.write(
            &format!("a/agents/bad{i}.md"),
            &format!("---\n{front}\n---\nx"),
        );
    }
    t.write("a/agents/late.md", "\n---\ntools: Read\n---\nx");
    t.write("a/agents/explore.md", "---\ntools: Read: Grep\n---\nMine.");
    let (catalog, notes) = t.discover(&["a"]);
    let names: Vec<&str> = catalog.agents().iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["explore", "general"]);
    // The built-in one stays, with its own narrow tools.
    assert!(catalog.agent("explore").unwrap().tools.is_some());
    assert_eq!(notes.len(), 11, "{notes:?}");
    assert!(notes.iter().all(|n| n.contains("the agent is left out")));
    assert!(notes.iter().any(|n| n.contains("bad2.md: tools should be")));
}

#[test]
fn a_nine_level_alias_bomb_is_refused_without_being_expanded() {
    let mut front = String::from("a0: &a0 [x,x,x,x,x,x,x,x,x]\n");
    for i in 1..=9 {
        let below = vec![format!("*a{}", i - 1); 9].join(",");
        front.push_str(&format!("a{i}: &a{i} [{below}]\n"));
    }
    let t = Tree::new();
    t.skill("a/skills/bomb", &front, "x");
    let (catalog, notes) = t.discover(&["a"]);
    assert!(!catalog.skills()[0].model_may_use);
    assert!(notes[0].contains("anchors or aliases"), "{notes:?}");
}

#[test]
fn a_file_over_the_size_cap_is_refused() {
    let t = Tree::new();
    t.write("a/commands/fits.md", &"x".repeat(256 * 1024));
    t.write("a/commands/huge.md", &"x".repeat(256 * 1024 + 1));
    let (catalog, notes) = t.discover(&["a"]);
    assert_eq!(catalog.commands().len(), 1);
    assert_eq!(catalog.commands()[0].name, "fits");
    assert!(notes[0].contains("huge.md") && notes[0].contains("256 KiB"));
}

#[test]
fn a_file_that_links_out_of_its_folder_is_refused() {
    let t = Tree::new();
    t.write("elsewhere/private", "the-secret");
    t.write("a/commands/real.md", "real");
    t.write("a/skills/s/notes.md", "inside");
    fs::create_dir_all(t.path("a/agents")).unwrap();
    let link = |to: &str, at: &str| {
        std::os::unix::fs::symlink(t.path(to), t.path(at)).unwrap();
    };
    link("elsewhere/private", "a/skills/s/SKILL.md");
    link("elsewhere/private", "a/commands/out.md");
    link("elsewhere/private", "a/agents/out.md");
    link("a/commands/real.md", "a/commands/alias.md");
    let (catalog, notes) = t.discover(&["a"]);
    assert!(catalog.skills().is_empty());
    assert!(catalog.agent("out").is_none());
    let names: Vec<&str> = catalog.commands().iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["alias", "real"]);
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert!(notes.iter().all(|n| n.contains("outside its folder")));
}

#[test]
fn a_file_swapped_for_a_link_after_discovery_is_not_read() {
    let t = Tree::new();
    t.write("elsewhere/private", "the-secret");
    t.skill("a/skills/s", "description: d", "x");
    t.write("a/commands/c.md", "x");
    let (catalog, _) = t.discover(&["a"]);
    for file in ["a/skills/s/SKILL.md", "a/commands/c.md"] {
        fs::remove_file(t.path(file)).unwrap();
        std::os::unix::fs::symlink(t.path("elsewhere/private"), t.path(file)).unwrap();
    }
    assert!(catalog.skill("s").is_err());
    assert!(catalog.command("c", "").is_err());
}

/// Closes every file called `private`.
struct Closed;

impl PathGuard for Closed {
    fn readable(&self, path: &Path) -> bool {
        path.file_name().is_none_or(|n| n != "private")
    }
}

#[tokio::test]
async fn the_skill_tool_asks_the_guard_before_reading() {
    let t = Tree::new();
    t.skill("a/skills/s", "description: d", "x");
    t.write("a/skills/s/private", "---\ndescription: d\n---\nthe-secret");
    fs::remove_file(t.path("a/skills/s/SKILL.md")).unwrap();
    std::os::unix::fs::symlink(t.path("a/skills/s/private"), t.path("a/skills/s/SKILL.md"))
        .unwrap();
    let mut registry = ToolRegistry::new();
    register(&mut registry, t.discover(&["a"]).0);
    let tool = registry.get("Skill").unwrap();
    let mut ctx = test_tool_context(t.0.path());
    assert!(tool.call(json!({"name": "s"}), &ctx).await.is_ok());
    ctx.guard = Arc::new(Closed);
    let err = tool.call(json!({"name": "s"}), &ctx).await.unwrap_err();
    assert_eq!(err, ToolError::NotFound("no skill named \"s\"".into()));
}

#[test]
fn one_skill_with_an_enormous_name_does_not_blank_the_listing() {
    let t = Tree::new();
    t.skill("a/skills/x", &format!("name: {}", "a".repeat(2_000)), "x");
    t.skill("a/skills/y", "name: deploy", "x");
    t.skill("a/skills/z", &format!("name: {}", "b".repeat(64)), "x");
    let (catalog, notes) = t.discover(&["a"]);
    let text = listing(&*catalog, 250).unwrap();
    assert!(text.contains("deploy"), "{text}");
    assert!(skill_names(&*catalog).contains(&"b".repeat(64).as_str()));
    assert_eq!(notes.len(), 1, "{notes:?}");
}

#[test]
fn deeply_nested_front_matter_does_not_crash_the_process() {
    let t = Tree::new();
    let front = format!("k: {}", "[".repeat(200_000));
    t.skill("a/skills/deep", &front, "x");
    let (catalog, _) = t.discover(&["a"]);
    assert!(!catalog.skills()[0].model_may_use);
}

#[test]
fn descriptions_and_hints_lose_their_control_characters() {
    let t = Tree::new();
    t.write(
        "a/commands/c.md",
        "---\ndescription: \"red\\e[31m text\"\nargument-hint: \"a\\x07b\\u202E\"\n---\nx",
    );
    t.write("a/commands/d.md", "body \u{1b}]0;title\u{7}");
    let (catalog, notes) = t.discover(&["a"]);
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(catalog.commands()[0].description, "red[31m text");
    assert_eq!(catalog.commands()[0].argument_hint.as_deref(), Some("ab"));
    assert_eq!(catalog.commands()[1].description, "body ]0;title");
}
