//! An Adroit Server faked in process: a link endpoint built on
//! `adroit_link::Server` whose `control` streams speak the work host's
//! conversation, answering each command as the script says.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use adroit_link::{Connection, Identity, Origin, PeerFile, Server};
use adroit_protocol::{
    Answer, Ask, CHANGE_NEEDS_AN_ID, Content, Event, EventKind, Hello, MutationState, Question,
    RemoteEndpoint, Request, Role, SPOKEN, SessionEvent, SessionReply, SessionRequest,
    SessionSummary, SessionsReply, decode, encode,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// How the fake work host answers.
#[derive(Clone)]
pub struct Script {
    /// Whether its hello says what a change is kept by, so changes are asked
    /// of it by an ID.
    pub stamps: bool,
    /// Whether it refuses every command asked without an ID, as a host of an
    /// earlier build refused a paired client's reads.
    pub refuse_plain: bool,
    /// Whether it hangs up once asked, before it answers.
    pub hang_up: bool,
    /// What a command run as `adroit <args>` in `cwd` with `input` writes.
    pub answer: fn(&[String], &Path, Option<&str>) -> Answer,
    /// The log every driven session holds.
    pub log: fn() -> Vec<SessionEvent>,
    /// The sessions its sessions stream lists.
    pub sessions: fn() -> Vec<SessionSummary>,
    /// Whether a subscription is held open once told the live event, as a
    /// session whose turn goes on.
    pub hold: bool,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            stamps: false,
            refuse_plain: false,
            hang_up: false,
            answer: echo,
            log: a_turn,
            sessions: || vec![listed_session()],
            hold: false,
        }
    }
}

/// A turn in which the agent asks which branch, and ends.
pub fn a_turn() -> Vec<SessionEvent> {
    let event = |seq, kind| SessionEvent { seq, at: 0, kind };
    vec![
        event(1, EventKind::TurnStarted { turn: "t1".into() }),
        event(
            2,
            EventKind::MessageStarted {
                message: "m1".into(),
                role: Role::Assistant,
            },
        ),
        event(
            3,
            EventKind::MessageDelta {
                message: "m1".into(),
                content: Content::Text {
                    text: "Reading the tests.".into(),
                },
            },
        ),
        event(
            4,
            EventKind::MessageEnded {
                message: "m1".into(),
            },
        ),
        event(
            5,
            EventKind::Asked {
                ask: "a1".into(),
                question: Question::Choice {
                    prompt: "Which branch?".into(),
                    options: vec!["main".into(), "dev".into()],
                    multiple: false,
                },
            },
        ),
        event(
            6,
            EventKind::TurnEnded {
                turn: "t1".into(),
                usage: None,
            },
        ),
    ]
}

/// A command that writes its words, and exits 0.
pub fn echo(args: &[String], _: &Path, _: Option<&str>) -> Answer {
    Answer::Ran {
        stdout: args.join(" "),
        stderr: String::new(),
        code: 0,
    }
}

pub struct FakeHost {
    script: Script,
    asked: Mutex<Vec<Ask>>,
    driven: Mutex<Vec<(String, SessionRequest)>>,
}

impl FakeHost {
    pub fn new(script: Script) -> Arc<Self> {
        Arc::new(Self {
            script,
            asked: Mutex::new(Vec::new()),
            driven: Mutex::new(Vec::new()),
        })
    }

    /// Every ask the host was asked, in order.
    pub fn asked(&self) -> Vec<Ask> {
        self.asked.lock().unwrap().clone()
    }

    /// The command lines run, with their folder and input, whether asked
    /// plainly or by an ID.
    pub fn ran(&self) -> Vec<(Vec<String>, PathBuf, Option<String>)> {
        self.asked()
            .into_iter()
            .filter_map(|ask| match ask {
                Ask::Run { args, cwd, input } => Some((args, cwd, input)),
                Ask::Apply { request, .. } => match *request {
                    Request::Ask { ask, .. } => match *ask {
                        Ask::Run { args, cwd, input } => Some((args, cwd, input)),
                        _ => None,
                    },
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    fn hello(&self) -> Hello {
        let endpoint = |generation: &str| RemoteEndpoint {
            instance: "fake".into(),
            generation: generation.into(),
            pid: 1,
            socket: "/fake.sock".into(),
            build: "fake".into(),
            protocols: vec![2],
        };
        Hello {
            speaks: SPOKEN.to_vec(),
            build: "fake".into(),
            endpoint: self.script.stamps.then(|| endpoint("work-1")),
            terminal: self.script.stamps.then(|| endpoint("terminal-1")),
            mutation_epoch: self.script.stamps.then_some(7),
        }
    }

    fn answer(&self, ask: Ask) -> Option<Answer> {
        self.asked.lock().unwrap().push(ask.clone());
        if self.script.hang_up {
            return None;
        }
        let run = |ask: &Ask| match ask {
            Ask::Run { args, cwd, input } => (self.script.answer)(args, cwd, input.as_deref()),
            other => Answer::Failed {
                text: format!("the fake runs no {other:?}"),
            },
        };
        Some(match &ask {
            Ask::Run { .. } if self.script.refuse_plain => Answer::Failed {
                text: CHANGE_NEEDS_AN_ID.into(),
            },
            Ask::Apply { request, .. } => match &**request {
                Request::Ask { ask, .. } => Answer::Mutation {
                    status: MutationState::Result {
                        answer: Box::new(run(ask)),
                    },
                },
                _ => Answer::Failed {
                    text: "the fake applies only asks".into(),
                },
            },
            ask => run(ask),
        })
    }

    /// Serves one `control` stream as the work host does.
    async fn serve_control(self: Arc<Self>, stream: adroit_link::Stream) {
        let (read, mut write) = tokio::io::split(adroit_link::pipe(stream));
        if write
            .write_all(encode(&self.hello()).as_bytes())
            .await
            .is_err()
        {
            return;
        }
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let reply = match decode::<Request>(&line) {
                Ok(Request::Hello { .. }) => Event::Welcome { version: SPOKEN[0] },
                Ok(Request::Ask { asked, ask }) => match self.answer(*ask) {
                    Some(answer) => Event::Answer { asked, answer },
                    None => return,
                },
                _ => continue,
            };
            if write.write_all(encode(&reply).as_bytes()).await.is_err() {
                return;
            }
        }
    }

    /// Every request asked on a session's stream, with the session's id.
    pub fn driven(&self) -> Vec<(String, SessionRequest)> {
        self.driven.lock().unwrap().clone()
    }

    /// Serves the session `session`'s stream as the server does: a request
    /// is done, a TUI is opened by `claude --resume`, and a subscription is
    /// sent the script's log from where it asks, that it has caught up, one
    /// event as it happens, and then ended.
    async fn serve_session(self: Arc<Self>, mut stream: adroit_link::Stream, session: String) {
        while let Ok(Some(message)) = stream.recv().await {
            let request: SessionRequest = serde_json::from_slice(&message).unwrap();
            self.driven
                .lock()
                .unwrap()
                .push((session.clone(), request.clone()));
            if self.script.hang_up {
                return;
            }
            let replies = match request {
                SessionRequest::Subscribe { from } => {
                    let log = (self.script.log)();
                    let end = log.last().map_or(0, |event| event.seq);
                    let mut replies: Vec<_> = log
                        .into_iter()
                        .filter(|event| event.seq >= from)
                        .map(SessionReply::Event)
                        .collect();
                    replies.push(SessionReply::CaughtUp { last: end });
                    replies.push(SessionReply::Event(SessionEvent {
                        seq: end + 1,
                        at: 0,
                        kind: EventKind::TurnStarted {
                            turn: "live".into(),
                        },
                    }));
                    for reply in replies {
                        let _ = stream.send(serde_json::to_vec(&reply).unwrap()).await;
                    }
                    if self.script.hold {
                        while let Ok(Some(_)) = stream.recv().await {}
                    }
                    stream.finish();
                    return;
                }
                SessionRequest::Tui { id } => vec![SessionReply::Tui {
                    id,
                    dir: "/work".into(),
                    command: vec!["claude".into(), "--resume".into(), "c-1".into()],
                }],
                SessionRequest::Answer { id, ask, .. } if ask == "gone" => {
                    vec![SessionReply::Failed {
                        id,
                        error: "no ask is open by that id".into(),
                    }]
                }
                SessionRequest::Start { id, .. }
                | SessionRequest::Stop { id }
                | SessionRequest::Prompt { id, .. }
                | SessionRequest::Interrupt { id }
                | SessionRequest::Rename { id, .. }
                | SessionRequest::Forget { id }
                | SessionRequest::Answer { id, .. } => vec![
                    // Another client's answer is told on every stream.
                    SessionReply::Done {
                        id: "someone-else".into(),
                    },
                    SessionReply::Done { id },
                ],
            };
            for reply in replies {
                let _ = stream.send(serde_json::to_vec(&reply).unwrap()).await;
            }
        }
    }

    /// Serves every stream a link opens, until it closes.
    pub async fn serve(self: Arc<Self>, mut connection: Connection) {
        while let Some(stream) = connection.accept().await {
            match stream.name() {
                "control" => {
                    tokio::spawn(self.clone().serve_control(stream));
                }
                "sessions" => {
                    tokio::spawn(serve_sessions(stream, (self.script.sessions)()));
                }
                name if name.starts_with("session/") => {
                    let session = name["session/".len()..].to_string();
                    tokio::spawn(self.clone().serve_session(stream, session));
                }
                _ => stream.reset("unknown stream"),
            }
        }
    }
}

/// A link to `host` through a pipe in this process, as a client the server
/// knows.
pub async fn linked(host: Arc<FakeHost>) -> Connection {
    let dir = tempfile::tempdir().unwrap();
    let peers = Arc::new(PeerFile::open(dir.path().join("peers.json")).unwrap());
    let server = Server::new(Identity::generate(), peers);
    let fingerprint = server.identity().fingerprint();
    let client = Identity::generate();
    let (near, far) = tokio::io::duplex(1 << 20);
    let (server_read, server_write) = adroit_link::byte_stream(far);
    tokio::spawn(async move {
        let _dir = dir;
        if let Ok(adroit_link::Accepted::Link(connection)) = server
            .accept(server_read, server_write, Origin::SameUser)
            .await
        {
            host.serve(connection).await;
        }
    });
    let (read, write) = adroit_link::byte_stream(near);
    adroit_link::connect(read, write, &client, fingerprint)
        .await
        .unwrap()
}

/// A server whose clients are linked over sockets, its state in a folder of
/// its own.
pub struct Served {
    pub server: Arc<Server>,
    pub peers: Arc<PeerFile>,
    _state: tempfile::TempDir,
}

impl Served {
    fn new() -> Self {
        let state = tempfile::tempdir().unwrap();
        let peers = Arc::new(PeerFile::open(state.path().join("peers.json")).unwrap());
        let server = Arc::new(Server::new(Identity::generate(), peers.clone()));
        Self {
            server,
            peers,
            _state: state,
        }
    }

    /// Lets the client `identity` in, as pairing it would.
    pub fn knows(&self, identity: &Identity) {
        use adroit_link::Peers;
        self.peers.enroll(identity.fingerprint(), "test").unwrap();
    }
}

/// `host` served as this machine's server whose state folder is `dir`: its
/// key left in `server.json`, and links taken on `link.sock`.
#[cfg(unix)]
pub async fn serve_local(host: Arc<FakeHost>, dir: &Path) -> Served {
    let served = Served::new();
    std::fs::create_dir_all(dir).unwrap();
    adroit_link::local::publish(dir, served.server.identity()).unwrap();
    let listener =
        tokio::net::UnixListener::bind(dir.join(adroit_link::local::SOCKET_FILE)).unwrap();
    let server = served.server.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let origin = adroit_link::local::origin_of(&stream).unwrap_or(Origin::Elsewhere);
            let (server, host) = (server.clone(), host.clone());
            tokio::spawn(async move {
                let (read, write) = adroit_link::byte_stream(stream);
                if let Ok(adroit_link::Accepted::Link(connection)) =
                    server.accept(read, write, origin).await
                {
                    host.serve(connection).await;
                }
            });
        }
    });
    served
}

/// `host` served over TCP to paired clients, and the address it listens on.
pub async fn serve_remote(host: Arc<FakeHost>) -> (Served, String) {
    let served = Served::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let server = served.server.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (server, host) = (server.clone(), host.clone());
            tokio::spawn(async move {
                let (read, write) = adroit_link::byte_stream(stream);
                if let Ok(adroit_link::Accepted::Link(connection)) =
                    server.accept(read, write, Origin::Elsewhere).await
                {
                    host.serve(connection).await;
                }
            });
        }
    });
    (served, address)
}

/// The one session the fake drives, as its sessions stream lists it.
pub fn listed_session() -> SessionSummary {
    SessionSummary {
        id: "s1".into(),
        agent: "codex".into(),
        dir: "/work".into(),
        name: Some("api".into()),
        conversation: Some("c-1".into()),
        code: Some("k7f3".into()),
        running: true,
        working: false,
        waiting: true,
        last: 6,
        ..SessionSummary::default()
    }
}

/// Serves the sessions stream as the server does: every session first, then
/// the first of them as it changes to stand idle, and as it is let go of; and
/// then ends it.
async fn serve_sessions(stream: adroit_link::Stream, sessions: Vec<SessionSummary>) {
    let mut replies = vec![SessionsReply::Listed {
        sessions: sessions.clone(),
    }];
    replies.extend(sessions.first().map(|session| SessionsReply::Changed {
        session: SessionSummary {
            working: false,
            waiting: false,
            ..session.clone()
        },
    }));
    replies.extend(sessions.first().map(|session| SessionsReply::Removed {
        id: session.id.clone(),
    }));
    for reply in replies {
        if stream
            .send(serde_json::to_vec(&reply).unwrap())
            .await
            .is_err()
        {
            return;
        }
    }
    stream.finish();
}
