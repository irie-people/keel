use super::*;

fn texts(command: &str) -> Vec<String> {
    analyse(command).parts.iter().map(Part::text).collect()
}

#[test]
fn splits_every_joint() {
    assert_eq!(
        texts("cd src && cargo test | tail -5; echo done & ls || pwd\nwc -l x"),
        [
            "cd src",
            "cargo test",
            "tail -5",
            "echo done",
            "ls",
            "pwd",
            "wc -l x"
        ]
    );
    assert_eq!(texts("(cd a; rm b)"), ["cd a", "rm b"]);
    assert_eq!(texts("{ rm b; }"), ["rm b"]);
}

#[test]
fn quotes_hide_joints_and_join_words() {
    assert_eq!(texts("echo 'a && b' \"c; d\""), ["echo a && b c; d"]);
    assert_eq!(texts(r#"g"i"t pu\sh"#), ["git push"]);
    assert!(analyse("echo 'open").opaque);
    assert!(analyse("echo \"open").opaque);
}

#[test]
fn substitutions_are_judged_and_opaque() {
    for c in [
        "echo $(rm -rf x)",
        "echo \"$(rm -rf x)\"",
        "echo `rm -rf x`",
        "diff <(rm -rf x) y",
    ] {
        let line = analyse(c);
        assert!(line.opaque, "{c}");
        assert!(line.parts.iter().any(|p| p.text() == "rm -rf x"), "{c}");
    }
    assert!(!analyse("echo $HOME").opaque);
    assert!(analyse("$CMD now").opaque);
    assert!(analyse("cat <<EOF\nhi\nEOF").opaque);
    assert!(analyse("$'\\x72m' x").opaque);
}

#[test]
fn wrappers_come_off() {
    for c in [
        "FOO=1 git push",
        "sudo -n -u alice git push",
        "env A=b git push",
        "timeout -k 3 5 git push",
        "nice -n 10 nohup git push",
        "/usr/bin/git push",
        "if git push; then true; fi",
    ] {
        assert_eq!(texts(c)[0], "git push", "{c}");
    }
    assert!(texts("bash -lc 'cd x && git push'").contains(&"git push".to_string()));
    assert!(texts("eval git push").contains(&"git push".to_string()));
}

#[test]
fn redirections_that_write_are_seen() {
    assert!(analyse("echo x > out.txt").parts[0].writes);
    assert!(analyse("echo x >>out.txt").parts[0].writes);
    assert!(analyse("make &> log").parts.iter().any(|p| p.writes));
    assert!(!analyse("make 2>&1").parts[0].writes);
    assert!(!analyse("ls missing 2>/dev/null").parts[0].writes);
    assert!(!analyse("wc -l < in.txt").parts[0].writes);
    assert_eq!(analyse("ls 2>/dev/null").parts[0].text(), "ls");
    assert!(
        analyse("cat < in.txt").parts[0]
            .all_words
            .contains(&"in.txt".to_string())
    );
}

#[test]
fn readers_are_told_from_the_rest() {
    for c in [
        "ls -la src",
        "git status -sb && git log --oneline -5 | head -3",
        "grep -rn foo . 2>/dev/null",
        "find . -name '*.rs'",
    ] {
        assert!(only_reads(&analyse(c)), "{c}");
    }
    for c in [
        "",
        "rm x",
        "ls > files.txt",
        "find . -delete",
        "find . -execdir rm {} +",
        "git push",
        "git diff --output=x",
        "cat $(ls)",
        "sort -o x x",
        "PATH=. ls",
        "sudo cat x",
        "ls | xargs rm",
        "ls | xargs cat",
        "date -s tomorrow",
    ] {
        assert!(!only_reads(&analyse(c)), "{c}");
    }
}
