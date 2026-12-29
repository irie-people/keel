//! A place for tests: keel over folders of its own, talking to a scripted
//! model. Nothing here reads the real home folder, the real config or the
//! network.

use crate::factory::{Env, Factory, Flags};
use crate::providers::Providers;
use keel_core::event::{Event, EventKind};
use keel_core::host::{HostError, HostFactory, OpenFrom, OpenRequest, SessionHost};
use keel_core::provider::ProviderRegistry;
use keel_core::testing::{AutoApprover, ScriptedProvider};
use keel_core::{EventSink, KeelConfig, util};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The model every session of a lab talks to.
pub const MODEL: &str = "scripted/scripted-model";

/// What a session told its front end, in order.
#[derive(Clone, Default)]
pub struct Seen(Arc<Mutex<Vec<Event>>>);

impl Seen {
    pub fn sink(&self) -> EventSink {
        let seen = self.0.clone();
        Arc::new(move |event: &Event| {
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(event.clone());
        })
    }

    pub fn events(&self) -> Vec<Event> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The notes the user was shown.
    pub fn warnings(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|event| match event.kind {
                EventKind::Warning { text } => Some(text),
                _ => None,
            })
            .collect()
    }
}

pub struct Lab {
    /// Keeps the folders until the test ends.
    _dir: tempfile::TempDir,
    pub home: PathBuf,
    /// Where sessions are started.
    pub project: PathBuf,
    /// keel's own config folder: skills, commands and agents can be put here.
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub model: Arc<ScriptedProvider>,
    pub factory: Arc<Factory>,
    config: KeelConfig,
    providers: Arc<Providers>,
}

impl Lab {
    /// A lab with no sandbox and no checkpoints, so that a session starts
    /// no program of its own.
    pub fn new() -> Self {
        Self::build(|_, _, _| {})
    }

    /// A lab whose config and flags `set` may change; it is given the
    /// project's folder. The flags start as [`Lab::new`] has them.
    pub fn build(set: impl FnOnce(&Path, &mut KeelConfig, &mut Flags)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = util::real(dir.path());
        let folder = |name: &str| {
            let path = root.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        };
        let (home, project) = (folder("home"), folder("project"));
        let (config_dir, data_dir) = (folder("config"), folder("data"));

        let model = Arc::new(ScriptedProvider::new());
        let mut registry = ProviderRegistry::new("scripted");
        registry.register(model.clone());
        let providers = Arc::new(Providers {
            registry,
            ollamas: BTreeMap::new(),
            api_key_env: "KEEL_LAB_HAS_NO_KEY".to_string(),
            local: BTreeSet::new(),
        });

        let mut config = KeelConfig {
            model: Some(MODEL.to_string()),
            ..KeelConfig::default()
        };
        let mut flags = Flags {
            no_sandbox: true,
            no_checkpoints: true,
            ..Flags::default()
        };
        set(&project, &mut config, &mut flags);

        let env = Env {
            home: home.clone(),
            data_dir: data_dir.clone(),
            config_dir: config_dir.clone(),
            fixed: Some((config.clone(), providers.clone())),
        };
        let factory = Factory::new(flags, env).unwrap();
        Self {
            _dir: dir,
            home,
            project,
            config_dir,
            data_dir,
            model,
            factory,
            config,
            providers,
        }
    }

    /// Another keel over the same folders, as a second process would be.
    pub fn another(&self, flags: Flags) -> Arc<Factory> {
        let env = Env {
            home: self.home.clone(),
            data_dir: self.data_dir.clone(),
            config_dir: self.config_dir.clone(),
            fixed: Some((self.config.clone(), self.providers.clone())),
        };
        Factory::new(flags, env).unwrap()
    }

    /// Everything the model was told at its last call, as JSON text: what
    /// the user said, and what its tools answered.
    pub fn told(&self) -> String {
        let requests = self.model.requests();
        let last = requests.last().map(|request| &request.messages);
        serde_json::to_string(&last).unwrap()
    }

    /// Write a file under one of the lab's folders.
    pub fn write(&self, path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// A request to open a session in the project, with every question
    /// answered yes.
    pub fn request(&self, from: OpenFrom, seen: &Seen) -> OpenRequest {
        let mut request = OpenRequest::new(
            self.project.clone(),
            Arc::new(AutoApprover::allow()),
            seen.sink(),
        );
        request.from = from;
        request
    }

    /// Open a session in the project.
    pub async fn open(
        &self,
        from: OpenFrom,
        seen: &Seen,
    ) -> Result<Arc<dyn SessionHost>, HostError> {
        self.factory.open(self.request(from, seen)).await
    }
}
