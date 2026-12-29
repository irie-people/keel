//! The macOS sandbox a command runs in: it may write to its project, the temp
//! folders and build caches, read all but what the user closed, and talk to
//! this machine only. Seatbelt (`sandbox-exec`) holds it in the kernel, so it
//! covers whatever the command starts.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The system services a build or a script needs: users and groups, the log,
/// notifications, temp folders, file events, certificates, network settings.
const SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.system.opendirectoryd.membership",
    "com.apple.system.logger",
    "com.apple.system.notification_center",
    "com.apple.logd",
    "com.apple.diagnosticd",
    "com.apple.bsd.dirhelper",
    "com.apple.FSEvents",
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.SystemConfiguration.configd",
    "com.apple.SystemConfiguration.DNSConfiguration",
];

/// What sandboxed commands may touch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sandbox {
    /// Folders they may write to, besides the working directory.
    pub writable: Vec<PathBuf>,
    /// Regular expressions of paths they may not read (nor write).
    pub unreadable: Vec<String>,
    /// Regular expressions of paths they may not write.
    pub unwritable: Vec<String>,
    /// Folders they may never write, wherever they work: keel's own. The copy
    /// a subagent works in is the one part that stays open.
    pub closed: Vec<PathBuf>,
    /// The copy of the project they work in, for a subagent that has its own.
    pub copy: Option<ProjectCopy>,
    /// Whether they may reach the network. This machine's own ports always answer.
    pub network: bool,
    /// The user's home: working there, or above it, opens nothing to writes.
    pub home: PathBuf,
}

/// A subagent's own copy of the project: a git worktree, not on a branch. To
/// commit there takes git's objects and the worktree's own git folder, so that
/// is all of the shared git folder its commands may write: the project's
/// branches, its stash, its `HEAD` and its index stay as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCopy {
    /// Its top folder.
    pub top: PathBuf,
    /// The git folder it shares with the project, and its own one in there.
    /// Read when the session starts, since the copy's `.git` file, which names
    /// them, is the subagent's to change.
    pub git: Option<(PathBuf, PathBuf)>,
}

/// Whether commands can be sandboxed here: macOS, and not inside another
/// sandbox, which allows no second one.
pub async fn available() -> bool {
    if !cfg!(target_os = "macos") {
        return false;
    }
    tokio::process::Command::new(SANDBOX_EXEC)
        .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success())
}

impl Sandbox {
    /// The program and the arguments that run `shell -c command` inside.
    pub(crate) fn wrap(&self, shell: &Path, command: &str, cwd: &Path) -> (PathBuf, Vec<String>) {
        let args = vec![
            "-p".to_string(),
            self.profile(cwd),
            shell.display().to_string(),
            "-c".to_string(),
            command.to_string(),
        ];
        (PathBuf::from(SANDBOX_EXEC), args)
    }

    /// The Seatbelt profile. A later line wins over an earlier one.
    pub fn profile(&self, cwd: &Path) -> String {
        let mut p = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
        let mut open = vec![
            PathBuf::from("/dev"),
            "/private/tmp".into(),
            std::env::temp_dir(),
        ];
        let here = real(cwd);
        if !real(&self.home).starts_with(&here) {
            open.push(here);
        }
        if self.copy.is_none() {
            open.extend(git_dir(cwd));
        }
        open.extend(self.writable.iter().cloned());
        for dir in open {
            let _ = writeln!(p, "(allow file-write* (subpath {}))", quoted(&real(&dir)));
        }
        for dir in &self.closed {
            deny_folder(&mut p, &real(dir));
        }
        if let Some(copy) = &self.copy {
            if let Some((shared, own)) = &copy.git {
                let (shared, own) = (real(shared), real(own));
                deny_folder(&mut p, &shared);
                let objects = shared.join("objects");
                for dir in [&objects, &own] {
                    let _ = writeln!(p, "(allow file-write* (subpath {}))", quoted(dir));
                }
                // Where git finds more objects, and what ties the worktree to
                // the project and to its settings.
                let _ = writeln!(
                    p,
                    "(deny file-write* (subpath {}))",
                    quoted(&objects.join("info"))
                );
                for name in ["gitdir", "commondir", "config.worktree"] {
                    let _ = writeln!(
                        p,
                        "(deny file-write* (literal {}))",
                        quoted(&own.join(name))
                    );
                }
                for dir in [&objects, &own] {
                    let _ = writeln!(p, "(deny file-write-unlink (literal {}))", quoted(dir));
                }
            }
            let top = quoted(&real(&copy.top));
            let _ = writeln!(p, "(allow file-write* (subpath {top}))");
        }
        // Files that run or grant something later: not for a command to change.
        p.push_str("(deny file-write* (regex #\"/[.]git/(hooks|config)(/.*)?$\"))\n");
        p.push_str("(deny file-write* (regex #\"/[.](claude|keel)(/.*)?$\"))\n");
        // Nor may the repository be moved aside, changed and moved back.
        p.push_str("(deny file-write-unlink (regex #\"/[.]git$\"))\n");
        for r in &self.unwritable {
            let _ = writeln!(p, "(deny file-write* (regex #\"{r}\"))");
        }
        for r in &self.unreadable {
            let _ = writeln!(p, "(deny file-read* file-write* (regex #\"{r}\"))");
        }
        // No other program may be asked to do what the command may not: system
        // services are closed but for these, so `open`, Apple events, the
        // keychain and launchd do not answer. Unix sockets (tmux, ssh-agent,
        // Docker) go with the network.
        p.push_str("(deny appleevent-send)\n(deny job-creation)\n(deny mach-lookup)\n");
        p.push_str("(allow mach-lookup");
        for service in SERVICES {
            let _ = write!(p, " (global-name \"{service}\")");
        }
        if self.network {
            p.push_str(" (global-name \"com.apple.dnssd.service\")");
        }
        p.push_str(")\n");
        if !self.network {
            p.push_str(
                "(deny network*)\n\
                 (allow network-bind network-inbound (local ip \"localhost:*\"))\n\
                 (allow network-outbound (remote ip \"localhost:*\"))\n",
            );
        }
        p
    }

    /// A word for the model when a failure looks like the sandbox's doing.
    pub(crate) fn hint(&self, text: &str) -> Option<&'static str> {
        if nested(text) {
            return Some(NESTED);
        }
        const SIGNS: &[&str] = &[
            "Operation not permitted",
            "Could not resolve host",
            "nodename nor servname",
            "Permission denied",
            "Network is unreachable",
        ];
        SIGNS.iter().any(|s| text.contains(s)).then_some(WAY_OUT)
    }
}

/// The words `sandbox-exec` prints when the kernel refuses to sandbox a
/// process that is already sandboxed. A tool that had a subprocess sandboxed
/// then reports that subprocess as broken rather than as what it was: a Swift
/// build says its macro plugin server "produced malformed response" and gives
/// no hint of the sandbox at all.
const NESTED_SIGN: &str = "sandbox_apply";

/// Whether a failure came from a sandbox inside this one, which macOS does
/// not allow: there is nothing to open here, and no way to widen this profile
/// would help. The command must turn its own sandbox off instead.
fn nested(text: &str) -> bool {
    text.contains(NESTED_SIGN)
}

const NESTED: &str = "\n[this ran in the sandbox, and the command tried to start a sandbox of its \
     own inside it. macOS allows no sandbox inside another, so that one cannot start: the \
     profile here is not too tight, and asking to run the command outside the sandbox will \
     not help. Have the tool turn its own sandbox off instead, so this one still holds. For \
     Swift that is \
     `--disable-sandbox` on `swift build` or `swift test`, and \
     `-Xswiftc -disable-sandbox` when a build passes flags on to the compiler, which is how \
     a macro plugin server is run; other tools have a flag of the same kind. A macro or \
     plugin error naming a plugin server, with nothing else to point at, is usually this.]";

const WAY_OUT: &str = "\n[this ran in the sandbox: writes only in the working directory and temp \
     folders, no network. If the task truly needs more, call Bash again with \"unsandboxed\": \
     true, which asks the user]";

/// Close `dir` to writes, and keep each folder above it from being moved: a
/// command could otherwise move one aside, change what is inside and move it
/// back.
fn deny_folder(profile: &mut String, dir: &Path) {
    let _ = writeln!(profile, "(deny file-write* (subpath {}))", quoted(dir));
    for above in dir.ancestors().skip(1) {
        let _ = writeln!(
            profile,
            "(deny file-write-unlink (literal {}))",
            quoted(above)
        );
    }
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn quoted(path: &Path) -> String {
    let text = path.display().to_string();
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The git folder that commits made in `cwd` write to: the repository's own,
/// or, in a linked worktree, the one it shares.
fn git_dir(cwd: &Path) -> Option<PathBuf> {
    let dot = cwd
        .ancestors()
        .map(|d| d.join(".git"))
        .find(|p| p.exists())?;
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let named = text.trim().strip_prefix("gitdir:")?.trim();
    let own = dot.parent()?.join(named);
    // <repo>/.git/worktrees/<name> says where the shared folder is.
    let shared = std::fs::read_to_string(own.join("commondir")).ok()?;
    let shared = real(&own.join(shared.trim()));
    // The `.git` file came with the folder; believe it only as far as a real
    // worktree goes, whose entry points back here.
    let back = std::fs::read_to_string(own.join("gitdir")).ok()?;
    (real(Path::new(back.trim())) == real(&dot)).then_some(shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_home_folder_itself_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        // Two folders down: the temp folder itself is open to every command.
        let home = dir.path().canonicalize().unwrap().join("homes/alice");
        let project = home.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let s = Sandbox {
            home: home.clone(),
            ..Sandbox::default()
        };
        let line = |p: &Path| format!("(allow file-write* (subpath {}))", quoted(p));
        assert!(s.profile(&project).contains(&line(&project)));
        assert!(!s.profile(&home).contains(&line(&home)));
        assert!(
            !s.profile(home.parent().unwrap())
                .contains(&line(home.parent().unwrap()))
        );
    }

    #[test]
    fn a_worktrees_shared_folder_is_found_only_when_it_points_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let own = root.join("repo/.git/worktrees/w");
        let tree = root.join("w");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(tree.join("sub")).unwrap();
        std::fs::write(tree.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        std::fs::write(own.join("gitdir"), format!("{}/.git\n", tree.display())).unwrap();
        assert_eq!(git_dir(&tree.join("sub")), Some(root.join("repo/.git")));
        assert_eq!(git_dir(&root.join("repo")), Some(root.join("repo/.git")));
        std::fs::write(own.join("gitdir"), "/elsewhere/.git\n").unwrap();
        assert_eq!(git_dir(&tree), None);
    }

    #[test]
    fn paths_are_quoted() {
        assert_eq!(quoted(Path::new("/a \"b\"\\c")), r#""/a \"b\"\\c""#);
    }

    /// What a Swift build using a macro printed inside the profile: the kernel
    /// refuses the sandbox swiftc starts for its plugin server, and the build
    /// then blames the plugin server. Kept as it came, with the paths and the
    /// toolchain out.
    const SWIFT_MACRO_FAILURE: &str = "\
error: 'app': Invalid manifest (compiled with: [\"swiftc\", ...])
sandbox-exec: sandbox_apply: Operation not permitted";

    const SWIFT_MACRO_PLUGIN_FAILURE: &str = "\
sandbox-exec: sandbox_apply: Operation not permitted
error: external macro implementation type 'Macros.Thing' could not be found for
macro 'Thing()'; 'swift-plugin-server' produced malformed response";

    #[test]
    fn a_sandbox_inside_the_sandbox_gets_the_flags_and_not_the_way_out() {
        let s = Sandbox::default();
        for text in [SWIFT_MACRO_FAILURE, SWIFT_MACRO_PLUGIN_FAILURE] {
            let hint = s.hint(text).expect("a hint");
            assert!(hint.contains("--disable-sandbox"), "{hint}");
            assert!(hint.contains("-Xswiftc -disable-sandbox"), "{hint}");
            // Not the way out: this profile is not what stopped the build.
            assert!(!hint.contains("unsandboxed"), "{hint}");
        }
    }

    #[test]
    fn an_ordinary_denial_still_offers_the_way_out() {
        let hint = Sandbox::default()
            .hint("cat: /secret/key: Operation not permitted")
            .expect("a hint");
        assert!(hint.contains("unsandboxed"), "{hint}");
        assert!(!hint.contains("--disable-sandbox"), "{hint}");
    }

    #[test]
    fn a_failure_that_is_not_the_sandboxs_gets_no_hint() {
        assert!(Sandbox::default().hint("error: no such file").is_none());
        // A plugin server that is simply broken cannot be told from one the
        // kernel would not let start, so only the kernel's own line decides.
        assert!(
            Sandbox::default()
                .hint("'swift-plugin-server' produced malformed response")
                .is_none()
        );
    }

    /// Writes the profile a command would run under, so a tool outside keel
    /// can be tried in it: `KEEL_PROBE_CWD` says the working directory,
    /// `KEEL_PROBE_OUT` where to write, and `target/probe.sb` under the
    /// workspace is the default for both.
    #[test]
    #[ignore]
    fn the_profile_of_a_probe() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cwd = std::env::var("KEEL_PROBE_CWD").unwrap_or_else(|_| root.display().to_string());
        let out = std::env::var("KEEL_PROBE_OUT")
            .unwrap_or_else(|_| root.join("target/probe.sb").display().to_string());
        // A home that is not the working directory, so the profile is the one
        // a command in a project gets.
        let written = Sandbox {
            home: PathBuf::from("/nonexistent"),
            ..Sandbox::default()
        }
        .profile(Path::new(&cwd));
        std::fs::write(&out, written).expect("the profile is written");
        println!("wrote {out}");
    }
}
