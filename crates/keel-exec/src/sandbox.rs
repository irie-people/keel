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
    /// Whether they may reach the network. This machine's own ports always answer.
    pub network: bool,
    /// The user's home: working there, or above it, opens nothing to writes.
    pub home: PathBuf,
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
        open.extend(git_dir(cwd));
        open.extend(self.writable.iter().cloned());
        for dir in open {
            let _ = writeln!(p, "(allow file-write* (subpath {}))", quoted(&real(&dir)));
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
        const SIGNS: &[&str] = &[
            "Operation not permitted",
            "Could not resolve host",
            "nodename nor servname",
            "Permission denied",
            "Network is unreachable",
        ];
        SIGNS.iter().any(|s| text.contains(s)).then_some(
            "\n[this ran in the sandbox: writes only in the working directory and temp folders, \
             no network. If the task truly needs more, call Bash again with \"unsandboxed\": true, \
             which asks the user]",
        )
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
}
