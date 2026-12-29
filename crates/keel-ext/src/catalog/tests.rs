mod refusals;

use super::*;
use keel_core::testing::test_tool_context;
use keel_core::tool::{ToolLimits, ToolRegistry};
use keel_core::util::estimate_tokens;
use keel_core::{AccessKind, ToolError};
use serde_json::json;
use std::fs;

/// A temp folder holding the folders a caller would hand over.
struct Tree(tempfile::TempDir);

impl Tree {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.path().join(rel)
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn skill(&self, rel: &str, front: &str, body: &str) {
        self.write(
            &format!("{rel}/SKILL.md"),
            &format!("---\n{front}\n---\n{body}"),
        );
    }

    fn discover(&self, dirs: &[&str]) -> (Arc<dyn Catalog>, Vec<String>) {
        discover(&dirs.iter().map(|d| self.path(d)).collect::<Vec<_>>())
    }
}

fn skill_names(catalog: &dyn Catalog) -> Vec<&str> {
    catalog.skills().iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn finds_each_kind_and_honours_the_flags() {
    let t = Tree::new();
    t.skill("a/skills/deploy", "description: Ship it", "steps");
    t.skill(
        "a/skills/manual",
        "name: by-hand\ndescription: |\n  Only\n  by hand\ndisable-model-invocation: yes",
        "x",
    );
    t.skill(
        "a/skills/background",
        "user-invocable: false",
        "# Old system\n",
    );
    t.write(
        "a/commands/fix.md",
        "---\ndescription: Fix a thing\nargument-hint: [issue]\n---\nFix it",
    );
    t.write(
        "a/agents/review.md",
        "---\ndescription: Reviews\n---\nReview.",
    );
    let (catalog, notes) = t.discover(&["a", "missing"]);
    assert_eq!(notes, Vec::<String>::new());
    assert_eq!(skill_names(&*catalog), ["background", "by-hand", "deploy"]);
    let [background, manual, deploy] = catalog.skills() else {
        panic!("three skills");
    };
    assert_eq!(
        (background.model_may_use, background.user_may_run),
        (true, false)
    );
    assert_eq!(background.description, "Old system");
    assert_eq!((manual.model_may_use, manual.user_may_run), (false, true));
    assert_eq!(manual.description, "Only by hand");
    assert_eq!((deploy.model_may_use, deploy.user_may_run), (true, true));
    assert_eq!(deploy.dir, t.path("a/skills/deploy"));
    let command = &catalog.commands()[0];
    assert_eq!(command.name, "fix");
    assert_eq!(command.description, "Fix a thing");
    assert_eq!(command.argument_hint.as_deref(), Some("[issue]"));
    assert_eq!(catalog.agent("review").unwrap().prompt, "Review.");
}

#[test]
fn a_later_folder_wins_and_says_so() {
    let t = Tree::new();
    t.skill("a/skills/s", "description: first", "one");
    t.skill("b/skills/s", "description: second", "two");
    t.write("a/commands/c.md", "one");
    t.write("b/commands/c.md", "two");
    t.write("a/agents/g.md", "one");
    t.write("b/agents/g.md", "two");
    let (catalog, notes) = t.discover(&["a", "b"]);
    assert_eq!(catalog.skills().len(), 1);
    assert_eq!(catalog.skills()[0].description, "second");
    assert!(catalog.skill("s").unwrap().ends_with("\n\ntwo"));
    assert_eq!(catalog.command("c", "").unwrap(), "two");
    assert_eq!(catalog.agent("g").unwrap().prompt, "two");
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert!(notes.iter().all(|n| n.contains("replaces")), "{notes:?}");
}

#[test]
fn bad_front_matter_is_noted_and_the_file_still_loads() {
    let t = Tree::new();
    t.skill("a/skills/broken", "description: [unclosed", "still here");
    t.write("a/commands/open.md", "---\ndescription: never closed\nbody");
    t.write("a/commands/bare.md", "no front matter at all");
    let (catalog, notes) = t.discover(&["a"]);
    assert_eq!(skill_names(&*catalog), ["broken"]);
    assert!(catalog.skill("broken").unwrap().ends_with("still here"));
    assert_eq!(catalog.commands().len(), 2);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(notes.iter().any(|n| n.contains("does not parse")));
    assert!(notes.iter().any(|n| n.contains("never closed")));
}

#[test]
fn a_file_that_cannot_be_read_is_noted() {
    let t = Tree::new();
    fs::create_dir_all(t.path("a/commands")).unwrap();
    fs::write(t.path("a/commands/binary.md"), [0xff, 0xfe, 0x00]).unwrap();
    let (catalog, notes) = t.discover(&["a"]);
    assert!(catalog.commands().is_empty());
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("binary.md"));
}

#[test]
fn a_skill_starts_with_its_folder_and_is_read_when_asked() {
    let t = Tree::new();
    t.skill("a/skills/s", "description: d", "old");
    let (catalog, _) = t.discover(&["a"]);
    t.skill("a/skills/s", "description: d", "new body");
    let text = catalog.skill("s").unwrap();
    let (first, rest) = text.split_once('\n').unwrap();
    assert!(first.contains(&t.path("a/skills/s").display().to_string()));
    assert_eq!(rest, "\nnew body");
    assert!(matches!(
        catalog.skill("nope"),
        Err(keel_core::ext::ExtError::NotFound { .. })
    ));
}

#[test]
fn commands_fill_their_placeholders() {
    let t = Tree::new();
    t.write("a/commands/all.md", "Run $ARGUMENTS now");
    t.write(
        "a/commands/words.md",
        "to=$1 from=$0 third=$ARGUMENTS[2] cost=\\$1",
    );
    t.write("a/commands/plain.md", "Do the thing.\n");
    t.write("a/commands/inject.md", "!`date` and @notes.md");
    t.write("a/commands/git/commit.md", "Commit.");
    let (catalog, _) = t.discover(&["a"]);
    let run = |name, args| catalog.command(name, args).unwrap();
    assert_eq!(run("all", "a  b"), "Run a  b now");
    assert_eq!(
        run("words", "'big cat' don't"),
        "to=don't from=big cat third=$ARGUMENTS[2] cost=$1"
    );
    assert_eq!(run("plain", "for alice"), "Do the thing.\n\nfor alice");
    assert_eq!(run("plain", "  "), "Do the thing.");
    // Words typed by the user are not expanded a second time.
    assert_eq!(run("all", "$1"), "Run $1 now");
    assert_eq!(run("words", "a b c"), "to=b from=a third=c cost=$1");
    assert_eq!(run("inject", ""), "!`date` and @notes.md");
    assert_eq!(run("git:commit", ""), "Commit.");
}

#[test]
fn agents_read_their_tools_model_and_turn_cap() {
    let t = Tree::new();
    t.write(
        "a/agents/one.md",
        "---\nname: reviewer\ndescription: Reviews code\ntools: Read, Bash(git log, git diff), Grep\nmodel: small\nmaxTurns: 7\n---\n\nYou review.\n",
    );
    t.write(
        "a/agents/two.md",
        "---\ntools:\n  - Read\n  - LS\nmodel: inherit\n---\nTwo.",
    );
    t.write(
        "a/agents/deny.md",
        "---\ndisallowedTools: Write, Bash(git push *)\n---\nD.",
    );
    t.write(
        "a/agents/list.md",
        "---\ndisallowedTools: [Edit, Bash]\n---\nL.",
    );
    let (catalog, notes) = t.discover(&["a"]);
    let one = catalog.agent("reviewer").unwrap();
    assert_eq!(one.description, "Reviews code");
    assert_eq!(one.prompt, "You review.");
    assert_eq!(
        one.tools.as_deref().unwrap(),
        ["Read", "Bash(git log, git diff)", "Grep"]
    );
    assert_eq!(one.model.as_deref(), Some("small"));
    assert_eq!(one.max_turns, Some(7));
    let two = catalog.agent("two").unwrap();
    assert_eq!(two.tools.as_deref().unwrap(), ["Read", "LS"]);
    assert_eq!(two.model, None);
    assert_eq!(one.disallowed_tools, Vec::<String>::new());
    let deny = catalog.agent("deny").unwrap();
    assert_eq!(deny.disallowed_tools, ["Write", "Bash(git push *)"]);
    assert_eq!(deny.tools, None);
    let list = catalog.agent("list").unwrap();
    assert_eq!(list.disallowed_tools, ["Edit", "Bash"]);
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn built_in_agents_are_there_and_a_file_replaces_one() {
    let (catalog, notes) = discover(&[]);
    assert!(notes.is_empty());
    let explore = catalog.agent("explore").unwrap();
    assert_eq!(
        explore.tools.as_deref().unwrap(),
        ["Read", "Grep", "Glob", "LS"]
    );
    assert!(estimate_tokens(&explore.prompt) <= 120);
    let general = catalog.agent("general").unwrap();
    assert_eq!(general.tools, None);
    assert!(estimate_tokens(&general.prompt) <= 80);

    let t = Tree::new();
    t.write("a/agents/explore.md", "Mine.");
    let (catalog, notes) = t.discover(&["a"]);
    assert_eq!(catalog.agent("explore").unwrap().prompt, "Mine.");
    assert_eq!(catalog.agents().len(), 2);
    assert!(notes[0].contains("replaces the built-in"), "{notes:?}");
}

#[test]
fn a_linked_skill_folder_is_read() {
    let t = Tree::new();
    t.skill("elsewhere/real", "description: linked", "body");
    fs::create_dir_all(t.path("a/skills")).unwrap();
    std::os::unix::fs::symlink(t.path("elsewhere/real"), t.path("a/skills/linked")).unwrap();
    std::os::unix::fs::symlink(t.path("gone"), t.path("a/skills/broken")).unwrap();
    let (catalog, notes) = t.discover(&["a"]);
    assert_eq!(skill_names(&*catalog), ["linked"]);
    assert!(catalog.skill("linked").unwrap().ends_with("body"));
    assert_eq!(notes.len(), 1, "{notes:?}");
}

#[test]
fn three_hundred_skills_fit_a_small_listing() {
    let t = Tree::new();
    for i in 0..300 {
        t.skill(
            &format!("a/skills/skill-{i:03}"),
            "description: Does one particular job that takes a while to describe",
            "x",
        );
    }
    t.skill("a/skills/aaa-hidden", "disable-model-invocation: true", "x");
    let (catalog, _) = t.discover(&["a"]);
    let text = listing(&*catalog, 250).unwrap();
    assert!(estimate_tokens(&text) <= 250, "{}", estimate_tokens(&text));
    let lines: Vec<&str> = text.lines().collect();
    let names = &lines[1..lines.len() - 1];
    assert!(names.len() > 40, "{text}");
    assert_eq!(names[0], "skill-000");
    assert!(names.iter().all(|n| n.starts_with("skill-")), "{text}");
    let last = lines[lines.len() - 1];
    assert!(
        last.starts_with(&format!("{} more", 300 - names.len())),
        "{last}"
    );
    assert!(last.contains("Skill") && last.contains("query"));
}

#[test]
fn a_short_listing_carries_descriptions_cut_to_fit() {
    let t = Tree::new();
    let long = "word ".repeat(60);
    for name in ["c", "a", "b"] {
        t.skill(
            &format!("a/skills/{name}"),
            &format!("description: {name} {long}"),
            "x",
        );
    }
    let (catalog, _) = t.discover(&["a"]);
    let full = listing(&*catalog, 1000).unwrap();
    assert!(
        full.contains(&format!("a: a {}", long.trim_end())),
        "{full}"
    );
    let cut = listing(&*catalog, 80).unwrap();
    assert!(estimate_tokens(&cut) <= 80, "{cut}");
    let lines: Vec<&str> = cut.lines().skip(1).collect();
    assert_eq!(lines.len(), 3);
    for (line, name) in lines.iter().zip(["a", "b", "c"]) {
        assert!(line.starts_with(&format!("{name}: {name} word")), "{line}");
        assert!(line.ends_with('…'), "{line}");
    }
    assert_eq!(listing(&*catalog, 0), None);
}

#[test]
fn no_skill_for_the_model_means_no_listing_and_no_tool() {
    let t = Tree::new();
    t.skill("a/skills/s", "disable-model-invocation: true", "x");
    let (catalog, _) = t.discover(&["a"]);
    assert_eq!(listing(&*catalog, 250), None);
    let mut registry = ToolRegistry::new();
    register(&mut registry, catalog);
    assert!(registry.is_empty());
}

#[tokio::test]
async fn the_skill_tool_loads_searches_and_refuses() {
    let t = Tree::new();
    t.skill("a/skills/deploy", "description: Ship the service", "ship");
    t.skill(
        "a/skills/notes",
        "description: Write release notes to ship",
        "w",
    );
    for i in 0..12 {
        t.skill(&format!("a/skills/tune-{i:02}"), "description: Tune", "x");
    }
    t.skill(
        "a/skills/secret",
        "description: ship\ndisable-model-invocation: true",
        "no",
    );
    let (catalog, _) = t.discover(&["a"]);
    let mut registry = ToolRegistry::new();
    register(&mut registry, catalog);
    let tool = registry.get("Skill").unwrap();
    let mut ctx = test_tool_context(t.0.path());

    let spec = serde_json::to_string(&tool.spec()).unwrap();
    assert!(estimate_tokens(&spec) <= 90, "{}", estimate_tokens(&spec));
    assert_eq!(tool.access(&json!({})), AccessKind::Read);

    let out = tool.call(json!({"name": "deploy"}), &ctx).await.unwrap();
    assert!(out.text_content().ends_with("\n\nship"));

    let out = tool
        .call(json!({"query": "SHIP service"}), &ctx)
        .await
        .unwrap();
    assert_eq!(
        out.text_content(),
        "deploy: Ship the service\nnotes: Write release notes to ship"
    );
    let out = tool.call(json!({"query": "tune"}), &ctx).await.unwrap();
    assert_eq!(out.text_content().lines().count(), 10);
    let out = tool.call(json!({"query": "zebra"}), &ctx).await.unwrap();
    assert_eq!(out.text_content(), "No skill matches.");

    for input in [json!({}), json!({"name": "", "query": " "})] {
        let err = tool.call(input, &ctx).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(ref m) if m.contains("name")));
    }
    let hidden = tool.call(json!({"name": "secret"}), &ctx).await;
    let missing = tool.call(json!({"name": "absent"}), &ctx).await;
    assert_eq!(
        hidden.unwrap_err(),
        ToolError::NotFound("no skill named \"secret\"".into())
    );
    assert_eq!(
        missing.unwrap_err(),
        ToolError::NotFound("no skill named \"absent\"".into())
    );

    ctx.limits = ToolLimits {
        max_output_bytes: 20,
        ..ToolLimits::default()
    };
    let out = tool.call(json!({"name": "deploy"}), &ctx).await.unwrap();
    assert!(out.text_content().contains("bytes left out"));
}

/// What a command file gives for `args`.
fn filled(body: &str, args: &str) -> String {
    let t = Tree::new();
    t.write("a/commands/c.md", body);
    t.discover(&["a"]).0.command("c", args).unwrap()
}

#[test]
fn typed_words_survive_a_body_that_mentions_a_price() {
    let out = filled("Keep the run under $5.", "fix the login");
    assert_eq!(out, "Keep the run under $5.\n\nfix the login");
}

#[test]
fn a_typed_backslash_does_not_escape_the_next_placeholder() {
    assert_eq!(filled("$0$1", r"dir\ file"), r"dir\file");
}
