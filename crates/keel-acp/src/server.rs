//! The agent's side of the connection: which method does what.
//!
//! Requests are read in order by one task. What must happen in that order (a
//! turn begins, a mode change takes its place, a session id is taken) happens
//! there; the rest of the work runs in a task of its own, so sessions do not
//! wait for each other and a cancel is always heard.

use crate::AcpOptions;
use crate::approve::ClientApprover;
use crate::content;
use crate::link::Link;
use crate::session::Session;
use crate::wire::{self, ClientCaps};
use futures::future::join_all;
use keel_core::config::McpServerConfig;
use keel_core::event::in_force;
use keel_core::host::{HostFactory, OpenFrom, OpenRequest};
use keel_core::ids::{Seq, SessionId};
use keel_core::rpc::{Incoming, Peer, RpcError};
use keel_core::util;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::task::TaskTracker;

/// Sessions in one page of `session/list`.
const PAGE: usize = 100;
/// How long what is under way may take to end once the client has left.
const LEAVE_GRACE: Duration = Duration::from_secs(15);
/// How long the last answers may take to be written: a client that stopped
/// reading must not keep keel alive.
const WRITE_GRACE: Duration = Duration::from_secs(5);

type Answer = Result<Value, RpcError>;

struct Server {
    peer: Peer,
    hosts: Arc<dyn HostFactory>,
    opts: AcpOptions,
    state: Mutex<State>,
    tasks: TaskTracker,
}

#[derive(Default)]
struct State {
    /// What the client can take; `None` until `initialize`.
    caps: Option<ClientCaps>,
    sessions: HashMap<String, Slot>,
    /// The client left: nothing opens any more.
    left: bool,
}

enum Slot {
    /// It is being opened or closed. The id stays taken meanwhile, so that
    /// two engines never write one log.
    Changing,
    Open(Arc<Session>),
}

/// What a client asked to open, before its folder is looked at.
struct Setup {
    from: OpenFrom,
    cwd: PathBuf,
    mcp_servers: BTreeMap<String, McpServerConfig>,
    caps: ClientCaps,
}

/// Why a session is not open, and the session when it has yet to be closed.
type Unopened = (RpcError, Option<Arc<Session>>);

pub async fn run<R, W>(hosts: Arc<dyn HostFactory>, opts: AcpOptions, input: R, output: W)
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (peer, mut incoming) = Peer::serve(input, output);
    let server = Arc::new(Server {
        peer,
        hosts,
        opts,
        state: Mutex::new(State::default()),
        tasks: TaskTracker::new(),
    });
    while let Some(message) = incoming.recv().await {
        match message {
            Incoming::Request { id, method, params } => {
                if let Err(error) = server.request(&id, &method, params) {
                    server.respond(id, Err(error));
                }
            }
            Incoming::Notification { method, params } => server.notification(&method, params),
            Incoming::Invalid { error, .. } => server.respond(Value::Null, Err(error)),
        }
    }
    server.leave().await;
}

impl Server {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn respond(&self, id: Value, answer: Answer) {
        // Closed: the client left without waiting for it.
        let _ = self.peer.respond(id, answer);
    }

    /// Answer `id` with what `work` comes to.
    fn answer_later<F>(self: &Arc<Self>, id: &Value, work: F)
    where
        F: Future<Output = Answer> + Send + 'static,
    {
        let (server, id) = (self.clone(), id.clone());
        self.tasks.spawn(async move {
            let answer = wire::caught(work).await.and_then(|answer| answer);
            server.respond(id, answer);
        });
    }

    /// Begin a request. An error is its answer; else the answer is sent, or
    /// will be by the task it started.
    fn request(self: &Arc<Self>, id: &Value, method: &str, params: Value) -> Result<(), RpcError> {
        if method == "initialize" {
            let asked: wire::Initialize = wire::params(params)?;
            self.state().caps = Some(ClientCaps::read(&asked.client_capabilities));
            self.respond(id.clone(), Ok(wire::initialized(&self.opts)));
            return Ok(());
        }
        let Some(caps) = self.state().caps else {
            return Err(RpcError::new(
                RpcError::INVALID_REQUEST,
                "the connection starts with initialize",
            ));
        };
        match method {
            // keel offers no sign-in, so there is nothing to do.
            "authenticate" => {
                let _: wire::Authenticate = wire::params(params)?;
                self.respond(id.clone(), Ok(json!({})));
            }
            "session/new" => {
                let setup = self.setup(params, OpenFrom::New, caps)?;
                let (server, id) = (self.clone(), id.clone());
                self.tasks.spawn(async move {
                    match wire::folder(&setup.cwd).await {
                        Ok(cwd) => server.open(id, setup, cwd, false).await,
                        Err(error) => server.respond(id, Err(error)),
                    }
                });
            }
            "session/load" | "session/resume" => {
                self.reopen(id, method == "session/load", params, caps)?;
            }
            "session/prompt" => self.prompt(id, params)?,
            "session/set_mode" => self.set_mode(id, params)?,
            "session/list" => {
                let asked: wire::ListSessions = wire::params(params)?;
                if let Some(cwd) = &asked.cwd {
                    wire::absolute(cwd)?;
                }
                let server = self.clone();
                self.answer_later(id, async move { server.list(asked).await });
            }
            "session/close" => {
                let asked: wire::OfSession = wire::params(params)?;
                self.close(id, &asked.session_id)?;
            }
            _ => return Err(RpcError::method_not_found(method)),
        }
        Ok(())
    }

    /// A notification has no answer, so one that makes no sense is dropped.
    fn notification(&self, method: &str, params: Value) {
        match method {
            "session/cancel" => {
                if let Ok(asked) = wire::params::<wire::OfSession>(params)
                    && let Ok(session) = self.session(&asked.session_id)
                {
                    session.link.cancel_turn();
                }
            }
            "$/cancel_request" => {
                let Ok(asked) = wire::params::<wire::CancelRequest>(params) else {
                    return;
                };
                // Only a turn takes long enough to be worth cancelling.
                for session in self.open_sessions() {
                    if let Some(turn) = session.link.turn()
                        && turn.request == asked.request_id
                    {
                        turn.cancel.cancel();
                    }
                }
            }
            _ => tracing::debug!(method, "acp: a notification keel does not know"),
        }
    }

    fn open_sessions(&self) -> Vec<Arc<Session>> {
        self.state()
            .sessions
            .values()
            .filter_map(|slot| match slot {
                Slot::Open(session) => Some(session.clone()),
                Slot::Changing => None,
            })
            .collect()
    }

    fn session(&self, id: &str) -> Result<Arc<Session>, RpcError> {
        match self.state().sessions.get(id) {
            Some(Slot::Open(session)) => Ok(session.clone()),
            Some(Slot::Changing) => Err(changing(id)),
            None => Err(wire::unknown_session(id)),
        }
    }

    /// Read what `session/new`, `session/load` and `session/resume` share.
    fn setup(&self, params: Value, from: OpenFrom, caps: ClientCaps) -> Result<Setup, RpcError> {
        let asked: wire::Setup = wire::params(params)?;
        let cwd = asked.cwd.unwrap_or_else(|| self.opts.cwd.clone());
        wire::absolute(&cwd)?;
        if !asked.system_prompt.is_null() {
            // Not offered in `initialize`; the protocol wants a refusal
            // rather than a session that quietly ignores it.
            return Err(RpcError::invalid_params(
                "keel does not take a systemPrompt",
            ));
        }
        Ok(Setup {
            from,
            cwd,
            mcp_servers: wire::mcp_servers(asked.mcp_servers)?,
            caps,
        })
    }

    /// `session/load` and `session/resume`: take the id, then open.
    fn reopen(
        self: &Arc<Self>,
        id: &Value,
        replay: bool,
        params: Value,
        caps: ClientCaps,
    ) -> Result<(), RpcError> {
        let wire::OfSession { session_id } = wire::params(params.clone())?;
        let stored =
            SessionId::parse(&session_id).map_err(|_| wire::unknown_session(&session_id))?;
        let setup = self.setup(params, OpenFrom::Resume(stored.clone()), caps)?;
        let session_id = stored.as_str().to_string();
        let old = {
            let mut state = self.state();
            match state.sessions.get(&session_id) {
                Some(Slot::Changing) => return Err(changing(&session_id)),
                Some(Slot::Open(session)) if session.link.is_busy() => {
                    return Err(wire::busy(&session_id));
                }
                _ => state.sessions.insert(session_id.clone(), Slot::Changing),
            }
        };
        let old = match old {
            Some(Slot::Open(old)) => Some(old),
            _ => None,
        };
        let (server, id) = (self.clone(), id.clone());
        self.tasks.spawn(async move {
            // Its slot is taken, so nothing else opens it meanwhile.
            match server.own_folder(&stored, &setup.cwd).await {
                Ok(cwd) => {
                    if let Some(old) = old {
                        old.close().await;
                    }
                    server.open(id, setup, cwd, replay).await;
                }
                Err(error) => {
                    server.put_back(&session_id, old).await;
                    server.respond(id, Err(error));
                }
            }
        });
        Ok(())
    }

    /// The folder a stored session is reopened in: only its own. What the
    /// user allowed in it was allowed for that project.
    async fn own_folder(&self, session: &SessionId, asked: &Path) -> Result<PathBuf, RpcError> {
        let cwd = wire::folder(asked).await?;
        let metas = wire::caught(self.hosts.list(None))
            .await?
            .map_err(|e| wire::host_error(e, None))?;
        let meta = metas
            .iter()
            .find(|meta| meta.id == *session)
            .ok_or_else(|| wire::unknown_session(session.as_str()))?;
        if util::real(&meta.cwd) != cwd {
            return Err(RpcError::invalid_params(format!(
                "session {session} belongs to another folder: {}",
                meta.cwd.display()
            )));
        }
        Ok(cwd)
    }

    /// A reopening was refused: the session is as open as it was before.
    async fn put_back(&self, id: &str, old: Option<Arc<Session>>) {
        let orphan = {
            let mut state = self.state();
            match old {
                Some(old) if !state.left => {
                    state.sessions.insert(id.to_string(), Slot::Open(old));
                    None
                }
                old => {
                    state.sessions.remove(id);
                    old
                }
            }
        };
        if let Some(old) = orphan {
            old.close().await;
        }
    }

    /// Open a session in `cwd`, answer `id`, and only then let its updates
    /// flow: the client cannot place an update of a session it does not know.
    async fn open(&self, id: Value, setup: Setup, cwd: PathBuf, replay: bool) {
        let wanted = match &setup.from {
            OpenFrom::Resume(session) => Some(session.as_str().to_string()),
            _ => None,
        };
        let link = Link::new(self.peer.clone(), cwd.clone(), setup.caps);
        let approver = Arc::new(ClientApprover::new(link.clone()));
        let mut request = OpenRequest::new(cwd, approver, link.sink());
        request.from = setup.from;
        request.mcp_servers = setup.mcp_servers;
        let opened = self
            .open_session(&link, request, wanted.as_deref(), replay)
            .await;
        let kept = opened.and_then(|(session, logged)| Ok((self.keep(session)?, logged)));
        match kept {
            Ok((session, logged)) => {
                let mut result = Map::new();
                if wanted.is_none() {
                    result.insert("sessionId".into(), json!(session.id));
                }
                result.insert("modes".into(), session.modes());
                self.respond(id, Ok(Value::Object(result)));
                link.go_live(logged);
                session.introduce();
            }
            Err((error, unkept)) => {
                if let Some(session) = unkept {
                    session.close().await;
                }
                link.shut();
                // Only now is its log free for another engine.
                if let Some(wanted) = &wanted {
                    self.state().sessions.remove(wanted);
                }
                self.respond(id, Err(error));
            }
        }
    }

    /// The open session, and for a stored one the last event of the log it
    /// came with.
    async fn open_session(
        &self,
        link: &Arc<Link>,
        request: OpenRequest,
        wanted: Option<&str>,
        replay: bool,
    ) -> Result<(Arc<Session>, Option<Seq>), Unopened> {
        let failed = |e| wire::host_error(e, wanted);
        let host = wire::caught(self.hosts.open(request))
            .await
            .and_then(|opened| opened.map_err(failed))
            .map_err(|e| (e, None))?;
        let id = host.id().as_str().to_string();
        link.set_id(&id);
        let session = Arc::new(Session::new(id, link.clone(), host));
        if wanted.is_none() {
            return Ok((session, None));
        }
        let events = wire::caught(session.host.history())
            .await
            .and_then(|read| read.map_err(failed));
        let events = match events {
            Ok(events) => events,
            Err(error) => return Err((error, Some(session))),
        };
        if replay {
            link.replay(&in_force(&events));
        } else {
            link.catch_up(&events);
        }
        let logged = events.last().map_or(0, |event| event.seq);
        Ok((session, Some(logged)))
    }

    /// Put an open session among the others, unless the client has left.
    fn keep(&self, session: Arc<Session>) -> Result<Arc<Session>, Unopened> {
        let mut state = self.state();
        if state.left {
            return Err((wire::closed(), Some(session)));
        }
        state
            .sessions
            .insert(session.id.clone(), Slot::Open(session.clone()));
        Ok(session)
    }

    fn prompt(self: &Arc<Self>, id: &Value, params: Value) -> Result<(), RpcError> {
        let asked: wire::Prompt = wire::params(params)?;
        let session = self.session(&asked.session_id)?;
        let input = content::to_input(asked.prompt)?;
        let running = session
            .link
            .begin_turn(id.clone())
            .ok_or_else(|| wire::busy(&session.id))?;
        let mode_set = session.mode_set();
        let (server, id) = (self.clone(), id.clone());
        self.tasks.spawn(async move {
            let _done = running.turn.done.clone().drop_guard();
            let answer = wire::caught(session.prompt(input, &running, mode_set))
                .await
                .and_then(|answer| answer);
            // First the turn is over, then the client hears of it: it may
            // send the next prompt at once.
            drop(running);
            server.respond(id, answer);
        });
        Ok(())
    }

    fn set_mode(self: &Arc<Self>, id: &Value, params: Value) -> Result<(), RpcError> {
        let asked: wire::SetMode = wire::params(params)?;
        let session = self.session(&asked.session_id)?;
        let mode = session.offered_mode(&asked.mode_id).ok_or_else(|| {
            RpcError::invalid_params(format!("{:?} is not a mode on offer", asked.mode_id))
        })?;
        let change = session.queue_mode();
        self.answer_later(id, async move { session.set_mode(mode, change).await });
        Ok(())
    }

    /// Closing a session that is not open succeeds: it is what was wanted.
    fn close(self: &Arc<Self>, id: &Value, session_id: &str) -> Result<(), RpcError> {
        let session = {
            let mut state = self.state();
            match state.sessions.get_mut(session_id) {
                Some(Slot::Changing) => return Err(changing(session_id)),
                Some(slot) => std::mem::replace(slot, Slot::Changing),
                None => {
                    self.respond(id.clone(), Ok(json!({})));
                    return Ok(());
                }
            }
        };
        let server = self.clone();
        self.answer_later(id, async move {
            if let Slot::Open(session) = session {
                session.close().await;
                server.state().sessions.remove(&session.id);
            }
            Ok(json!({}))
        });
        Ok(())
    }

    /// The stored sessions, a page at a time. The cursor is the last id of
    /// the page before.
    async fn list(&self, asked: wire::ListSessions) -> Answer {
        // Sessions are kept under the true path of their folder.
        let cwd = asked.cwd.as_deref().map(util::real);
        let metas = self
            .hosts
            .list(cwd.as_deref())
            .await
            .map_err(|e| wire::host_error(e, None))?;
        let start = match &asked.cursor {
            None => 0,
            Some(cursor) => {
                let last = metas.iter().position(|m| m.id.as_str() == cursor);
                last.ok_or_else(|| RpcError::invalid_params("unknown cursor"))? + 1
            }
        };
        let page = &metas[start..metas.len().min(start + PAGE)];
        let sessions: Vec<Value> = page
            .iter()
            .map(|m| {
                let mut info = json!({"sessionId": m.id, "cwd": m.cwd});
                if let Some(title) = &m.title {
                    info["title"] = json!(title);
                }
                info
            })
            .collect();
        let mut out = json!({"sessions": sessions});
        if start + page.len() < metas.len()
            && let Some(last) = page.last()
        {
            out["nextCursor"] = json!(last.id);
        }
        Ok(out)
    }

    /// The client closed its end: cancel every turn, let what was asked have
    /// its answer, and close every session and the connection.
    async fn leave(&self) {
        self.state().left = true;
        for session in self.open_sessions() {
            session.link.cancel_turn();
            session.link.stop_asking();
        }
        // A session that is still opening closes itself when it finds the
        // client gone.
        self.tasks.close();
        if tokio::time::timeout(LEAVE_GRACE, self.tasks.wait())
            .await
            .is_err()
        {
            tracing::warn!("acp: some requests did not end after the client left");
        }
        let sessions = self.open_sessions();
        self.state().sessions.clear();
        join_all(sessions.iter().map(|session| session.close())).await;
        self.peer.close();
        if tokio::time::timeout(WRITE_GRACE, self.peer.written())
            .await
            .is_err()
        {
            tracing::warn!("acp: the client did not read its last answers");
        }
    }
}

fn changing(id: &str) -> RpcError {
    RpcError::new(
        wire::BUSY,
        format!("session {id} is still opening or closing"),
    )
    .with_data(json!({"sessionId": id}))
}
