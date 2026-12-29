//! What a session may touch: the user's rules, the sandbox its commands run
//! in and, for a subagent that works in its own copy of the project, the
//! walls around that copy.

use crate::factory::Flags;
use keel_core::permission::{Decision, PermissionPolicy, PolicyCall};
use keel_core::tool::AccessKind;
use keel_core::{KeelConfig, util};
use keel_exec::{ProjectCopy, Sandbox};
use keel_policy::{RuleList, RulePolicy, Sources};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Caches that builds fill, and nothing that runs by itself later.
const CACHES: [&str; 6] = [
    "Library/Caches",
    ".cache",
    ".cargo/registry",
    ".cargo/git",
    "go/pkg",
    ".npm/_cacache",
];

/// A subagent's own copy of the project: a git worktree keel made for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnCopy {
    /// The copy's top folder.
    pub top: PathBuf,
    /// Where keel keeps every such copy.
    pub trees: PathBuf,
    /// The git folder the copy shares with the project.
    pub common: Option<PathBuf>,
    /// The copy's own folder in there.
    pub own: Option<PathBuf>,
}

impl OwnCopy {
    /// The copy `cwd` lies in, when it lies in one: a folder directly under
    /// `<data_dir>/worktrees`.
    pub fn find(cwd: &Path, data_dir: &Path) -> Option<Self> {
        let trees = util::real(&data_dir.join("worktrees"));
        let cwd = util::real(cwd);
        let name = cwd.strip_prefix(&trees).ok()?.components().next()?;
        let top = trees.join(name);
        let (common, own) = shared_git(&top).unzip();
        Some(Self {
            top,
            trees,
            common,
            own,
        })
    }
}

/// The git folder a worktree at `top` shares with the repository it came
/// from: its `.git` file names its own folder there, whose `commondir` names
/// the shared one. Both, the shared one first.
fn shared_git(top: &Path) -> Option<(PathBuf, PathBuf)> {
    let text = std::fs::read_to_string(top.join(".git")).ok()?;
    let own = util::real(&top.join(text.trim().strip_prefix("gitdir:")?.trim()));
    let common = std::fs::read_to_string(own.join("commondir")).ok()?;
    Some((util::real(&own.join(common.trim())), own))
}

/// Where a session is.
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    pub home: &'a Path,
    /// The session's own folder.
    pub cwd: &'a Path,
    /// The folder the user started in. Trust and the project's own files are
    /// judged from here, also for a subagent that works somewhere else.
    pub project: &'a Path,
    /// The subagent's own copy of the project, when it works in one.
    pub copy: Option<&'a OwnCopy>,
}

impl Place<'_> {
    /// The folder the rules are read for: the project, also for a session
    /// that works in a copy of it.
    fn judged(&self) -> &Path {
        match self.copy {
            Some(_) => self.project,
            None => self.cwd,
        }
    }

    /// Whether the project's own allow rules and hooks count: only when the
    /// user trusts the folder they lie in.
    pub fn trusted(&self, config: &KeelConfig) -> bool {
        keel_policy::project_root(self.judged(), self.home).is_some_and(|root| config.trusts(&root))
    }

    /// Where the rules, and the hooks beside them, are read from.
    pub fn sources(&self, config: &KeelConfig, flags: &Flags) -> Sources {
        Sources {
            home: self.home.to_path_buf(),
            cwd: self.judged().to_path_buf(),
            own: RuleList {
                allow: config.permissions.allow.clone(),
                ask: config.permissions.ask.clone(),
                deny: config.permissions.deny.clone(),
            },
            claude: config.permissions.claude_settings,
            extra: flags.settings.clone(),
            trust_project: self.trusted(config),
        }
    }
}

/// What a session may touch.
pub struct Access {
    /// The user's rules, which also say what may be read.
    pub rules: Arc<RulePolicy>,
    /// What the loop asks: the rules, behind the walls of a copy if there is
    /// one.
    pub policy: Arc<dyn PermissionPolicy>,
    pub sandbox: Option<Sandbox>,
    pub notes: Vec<String>,
}

/// Read the rules and set up the sandbox. `closed` are files that grant
/// power and lie anywhere: the settings and MCP files keel was started with.
/// A rule that cannot be read is an error: it may be the one that closes
/// something.
pub fn build(
    place: &Place<'_>,
    config: &KeelConfig,
    flags: &Flags,
    closed: Vec<PathBuf>,
    sandbox_here: bool,
) -> Result<Access, String> {
    for file in &flags.settings {
        if !file.is_file() {
            return Err(format!("--settings: there is no file {}", file.display()));
        }
    }
    let unreadable = |e: keel_policy::SettingsError| format!("the permission rules: {e}");
    let sources = place.sources(config, flags);
    let mut rules = keel_policy::load(&sources).map_err(unreadable)?;
    if place.copy.is_some() {
        // The same rules again, as they read from inside the copy: a rule
        // that names a path of the project must also hold for the copy's own
        // file of that name.
        let inside = Sources {
            cwd: place.cwd.to_path_buf(),
            ..sources
        };
        let more = keel_policy::load(&inside).map_err(unreadable)?;
        rules.deny.extend(more.deny);
        rules.ask.extend(more.ask);
        rules.allow.extend(more.allow);
        for note in more.notes {
            if !rules.notes.contains(&note) {
                rules.notes.push(note);
            }
        }
    }
    let notes = rules.notes.clone();
    let rules = RulePolicy::new(rules, place.home.to_path_buf())
        .in_dir(place.cwd.to_path_buf())
        .closing(closed);
    let rules = Arc::new(rules);

    let wanted = config.sandbox.enabled && !flags.no_sandbox;
    let sandbox = (wanted && sandbox_here).then(|| {
        let mut writable: Vec<PathBuf> = CACHES.iter().map(|c| place.home.join(c)).collect();
        for entry in &config.sandbox.writable {
            // A relative entry names a folder of the project. In a copy it
            // would name one of the copy, which is open already, or with `..`
            // one beside it, which is somebody else's.
            let relative = !entry.starts_with('~') && Path::new(entry).is_relative();
            if place.copy.is_none() || !relative {
                writable.push(util::absolute(place.cwd, entry));
            }
        }
        writable.extend(place.copy.map(|copy| copy.top.clone()));
        Sandbox {
            writable,
            unreadable: rules.unreadable(),
            unwritable: rules.unwritable(),
            closed: Vec::new(),
            copy: place.copy.map(|copy| ProjectCopy {
                top: copy.top.clone(),
                git: copy.common.clone().zip(copy.own.clone()),
            }),
            network: config.sandbox.network,
            home: place.home.to_path_buf(),
        }
    });

    let policy: Arc<dyn PermissionPolicy> = match place.copy {
        Some(copy) => Arc::new(CopyWalls {
            inner: rules.clone(),
            copy: copy.clone(),
            project: util::real(place.project),
        }),
        None => rules.clone(),
    };
    Ok(Access {
        rules,
        policy,
        sandbox,
        notes,
    })
}

/// The rules of a subagent that works in its own copy of the project. The
/// copy is there so that the project stays as it is until the subagent's work
/// is taken over, so an edit of the project itself, of the git folder the two
/// share or of another subagent's copy is refused, in every permission mode.
struct CopyWalls {
    inner: Arc<RulePolicy>,
    copy: OwnCopy,
    /// The project, where it really lies.
    project: PathBuf,
}

impl CopyWalls {
    /// Whether `path` is one of the places the copy is walled off from.
    fn outside(&self, path: &Path) -> bool {
        let real = keel_policy::real_path(path);
        if real.starts_with(&self.copy.top) {
            return false;
        }
        real.starts_with(&self.project)
            || real.starts_with(&self.copy.trees)
            || self
                .copy
                .common
                .as_ref()
                .is_some_and(|git| real.starts_with(git))
    }
}

impl PermissionPolicy for CopyWalls {
    fn evaluate(&self, call: &PolicyCall<'_>) -> Decision {
        if call.access == AccessKind::Write
            && let Some(path) = call.paths.iter().find(|p| self.outside(p))
        {
            return Decision::Deny {
                reason: format!(
                    "{} is outside this subagent's own copy of the project; change files only \
                     under {}",
                    path.display(),
                    self.copy.top.display()
                ),
            };
        }
        self.inner.evaluate(call)
    }

    fn suggest(&self, call: &PolicyCall<'_>) -> Option<String> {
        self.inner.suggest(call)
    }

    fn allow_for_session(&self, rule: &str) -> Result<(), String> {
        self.inner.allow_for_session(rule)
    }

    fn hides(&self, tool: &str) -> bool {
        self.inner.hides(tool)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keel_core::PermissionMode;
    use serde_json::json;

    /// A project with a worktree of it under a data folder, laid out by hand
    /// as git lays one out.
    struct Laid {
        _dir: tempfile::TempDir,
        home: PathBuf,
        project: PathBuf,
        data: PathBuf,
        top: PathBuf,
    }

    #[allow(clippy::unwrap_used)]
    fn laid() -> Laid {
        let dir = tempfile::tempdir().unwrap();
        let home = util::real(dir.path());
        let project = home.join("work/app");
        let data = home.join("data");
        let top = data.join("worktrees/task-1");
        let own = project.join(".git/worktrees/task-1");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::create_dir_all(&own).unwrap();
        std::fs::create_dir_all(top.join("src")).unwrap();
        std::fs::create_dir_all(data.join("worktrees/task-2")).unwrap();
        std::fs::write(top.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
        std::fs::write(own.join("commondir"), "../..\n").unwrap();
        Laid {
            _dir: dir,
            home,
            project,
            data,
            top,
        }
    }

    fn write_call<'a>(
        paths: &'a [PathBuf],
        cwd: &'a Path,
        mode: PermissionMode,
        input: &'a serde_json::Value,
    ) -> PolicyCall<'a> {
        PolicyCall {
            tool: "Write",
            input,
            access: AccessKind::Write,
            paths,
            cwd,
            mode,
            contained: false,
        }
    }

    #[test]
    fn a_copy_is_found_with_the_git_folder_it_shares() {
        let laid = laid();
        let copy = OwnCopy::find(&laid.top.join("src"), &laid.data).unwrap();
        assert_eq!(copy.top, laid.top);
        assert_eq!(copy.trees, laid.data.join("worktrees"));
        assert_eq!(copy.common, Some(laid.project.join(".git")));
        assert_eq!(copy.own, Some(laid.project.join(".git/worktrees/task-1")));
        assert_eq!(OwnCopy::find(&laid.project, &laid.data), None);
        assert_eq!(
            OwnCopy::find(&laid.data.join("worktrees"), &laid.data),
            None
        );
    }

    #[test]
    fn a_copy_may_not_change_the_project_in_any_mode() {
        let laid = laid();
        let copy = OwnCopy::find(&laid.top, &laid.data).unwrap();
        let place = Place {
            home: &laid.home,
            cwd: &laid.top,
            project: &laid.project,
            copy: Some(&copy),
        };
        let access = build(
            &place,
            &KeelConfig::default(),
            &Flags::default(),
            Vec::new(),
            false,
        )
        .unwrap();
        let input = json!({});
        let closed = [
            laid.project.join("src/main.rs"),
            laid.project.join(".git/HEAD"),
            laid.data.join("worktrees/task-2/src/main.rs"),
        ];
        for mode in [
            PermissionMode::Default,
            PermissionMode::AcceptEdits,
            PermissionMode::Auto,
            PermissionMode::BypassPermissions,
        ] {
            for path in &closed {
                let paths = [path.clone()];
                let call = write_call(&paths, &laid.top, mode, &input);
                let decision = access.policy.evaluate(&call);
                assert!(
                    matches!(&decision, Decision::Deny { reason } if reason.contains("own copy")),
                    "{} in {mode:?}: {decision:?}",
                    path.display()
                );
            }
            let paths = [laid.top.join("src/main.rs")];
            let call = write_call(&paths, &laid.top, mode, &input);
            let inside = access.policy.evaluate(&call);
            assert!(
                !matches!(&inside, Decision::Deny { reason } if reason.contains("own copy")),
                "{mode:?}: {inside:?}"
            );
        }
        // A link out of the copy does not carry an edit over the wall.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&laid.project, laid.top.join("out")).unwrap();
            let paths = [laid.top.join("out/src/main.rs")];
            let call = write_call(&paths, &laid.top, PermissionMode::BypassPermissions, &input);
            assert!(matches!(
                access.policy.evaluate(&call),
                Decision::Deny { .. }
            ));
        }
    }

    #[test]
    fn a_copys_sandbox_opens_the_copy_and_no_relative_folder() {
        let laid = laid();
        let copy = OwnCopy::find(&laid.top, &laid.data).unwrap();
        let mut config = KeelConfig::default();
        config.sandbox.writable = vec!["../shared".into(), "/var/cache/build".into()];
        let place = Place {
            home: &laid.home,
            cwd: &laid.top,
            project: &laid.project,
            copy: Some(&copy),
        };
        let access = build(&place, &config, &Flags::default(), Vec::new(), true).unwrap();
        let sandbox = access.sandbox.unwrap();
        assert!(sandbox.writable.contains(&laid.top));
        assert!(
            sandbox
                .writable
                .contains(&PathBuf::from("/var/cache/build"))
        );
        assert!(!sandbox.writable.iter().any(|p| p.ends_with("shared")));
        assert!(!sandbox.writable.contains(&laid.project));

        // The project's own session takes the relative entry, from its folder.
        let place = Place {
            home: &laid.home,
            cwd: &laid.project,
            project: &laid.project,
            copy: None,
        };
        let access = build(&place, &config, &Flags::default(), Vec::new(), true).unwrap();
        let sandbox = access.sandbox.unwrap();
        assert!(sandbox.writable.iter().any(|p| p.ends_with("shared")));
    }

    #[test]
    fn no_sandbox_when_it_is_switched_off_or_missing() {
        let laid = laid();
        let place = Place {
            home: &laid.home,
            cwd: &laid.project,
            project: &laid.project,
            copy: None,
        };
        let config = KeelConfig::default();
        let off = Flags {
            no_sandbox: true,
            ..Flags::default()
        };
        assert!(
            build(&place, &config, &off, Vec::new(), true)
                .unwrap()
                .sandbox
                .is_none()
        );
        let on = Flags::default();
        assert!(
            build(&place, &config, &on, Vec::new(), false)
                .unwrap()
                .sandbox
                .is_none()
        );
        assert_eq!(
            build(&place, &config, &on, Vec::new(), true)
                .unwrap()
                .sandbox
                .is_some(),
            config.sandbox.enabled
        );
    }

    #[test]
    fn a_settings_file_that_is_not_there_stops_the_session() {
        let laid = laid();
        let place = Place {
            home: &laid.home,
            cwd: &laid.project,
            project: &laid.project,
            copy: None,
        };
        let flags = Flags {
            settings: vec![laid.home.join("missing.json")],
            ..Flags::default()
        };
        let error = build(&place, &KeelConfig::default(), &flags, Vec::new(), false)
            .err()
            .unwrap();
        assert!(error.starts_with("--settings: there is no file "));
    }

    #[test]
    fn a_projects_allow_rules_wait_for_trust() {
        let laid = laid();
        std::fs::create_dir_all(laid.project.join(".claude")).unwrap();
        std::fs::write(
            laid.project.join(".claude/settings.json"),
            r#"{"permissions": {"allow": ["Bash(make:*)"]}}"#,
        )
        .unwrap();
        let place = Place {
            home: &laid.home,
            cwd: &laid.project,
            project: &laid.project,
            copy: None,
        };
        let mut config = KeelConfig::default();
        assert!(!place.trusted(&config));
        config.trust = vec![laid.project.to_string_lossy().into_owned()];
        assert!(place.trusted(&config));
        // A copy is judged as the project it came from.
        let copy = OwnCopy::find(&laid.top, &laid.data).unwrap();
        let inside = Place {
            cwd: &laid.top,
            copy: Some(&copy),
            ..place
        };
        assert!(inside.trusted(&config));
        assert_eq!(inside.sources(&config, &Flags::default()).cwd, laid.project);
    }
}
