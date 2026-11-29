//! What a session the server runs asks of it as itself: the command runs in
//! that session, whose credential and the folder of the server's delegation
//! socket it is handed in its environment, one JSON line each way.
//!
//! The server's sessions run on its own machine, so this socket is reached
//! there directly and never over a link.

use std::path::{Path, PathBuf};

use adroit_model::{Agent, AgentPermissions, SessionCode, SessionId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The credential a session acts with.
pub const TOKEN_ENV: &str = "ADROIT_DELEGATION_TOKEN";
/// The folder of the delegation socket of the server the session runs on.
pub const ROOT_ENV: &str = "ADROIT_DELEGATION_ROOT";

const VERSION: u32 = 1;
const MAX_FRAME: usize = 1024 * 1024;

/// How long a request waits for a server to listen again, as one being
/// replaced is stopped and its successor started.
const REPLACING: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
struct Request {
    version: u32,
    credential: String,
    command: Command,
    thread: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Response {
    result: Result<Value, Refusal>,
}

#[derive(Debug, Deserialize)]
struct Refusal {
    message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Command {
    Context,
    StartSession(StartSession),
}

/// A session to open beside the caller.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StartSession {
    pub prompt: String,
    pub dir: Option<PathBuf>,
    pub worktree: bool,
    pub base: Option<String>,
    pub agent: Option<Agent>,
    pub profile: Option<adroit_model::profile::ProfileId>,
    pub model: Option<String>,
    pub permissions: Option<AgentPermissions>,
    pub name: Option<String>,
    pub background: bool,
}

/// The answer to [`Command::Context`]: the caller's own session.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Caller {
    pub id: SessionId,
}

/// The answer to [`Command::StartSession`]: the session started.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Started {
    pub id: SessionId,
    pub code: SessionCode,
    pub name: String,
    pub dir: PathBuf,
}

/// The session this command runs in, by its credential and its server's
/// delegation folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acting {
    pub credential: String,
    pub root: PathBuf,
}

impl Acting {
    /// The session `var` says this runs in; none outside one.
    pub fn of(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let named = |name| var(name).filter(|value| !value.is_empty());
        Some(Self {
            credential: named(TOKEN_ENV)?,
            root: named(ROOT_ENV)?.into(),
        })
    }

    /// What the server answers `command` asked as this session, read as `T`.
    pub async fn ask_for<T: serde::de::DeserializeOwned>(
        &self,
        command: Command,
    ) -> Result<T, String> {
        let answer = self.ask(command).await?;
        serde_json::from_value(answer)
            .map_err(|e| format!("the server's answer is not understood: {e}"))
    }

    async fn ask(&self, command: Command) -> Result<Value, String> {
        use tokio::io::{AsyncWriteExt, BufReader};
        let stream = connect(&socket(&self.root))
            .await
            .map_err(|e| format!("cannot reach the server: {e}"))?;
        let (read, mut write) = tokio::io::split(stream);
        let mut line = serde_json::to_vec(&Request {
            version: VERSION,
            credential: self.credential.clone(),
            command,
            thread: None,
        })
        .map_err(|e| e.to_string())?;
        line.push(b'\n');
        write
            .write_all(&line)
            .await
            .map_err(|e| format!("the server went away: {e}"))?;
        let frame = read_frame(&mut BufReader::new(read))
            .await
            .map_err(|e| format!("the server went away: {e}"))?;
        let response: Response = serde_json::from_slice(&frame).map_err(|e| e.to_string())?;
        response.result.map_err(|refusal| refusal.message)
    }
}

async fn read_frame(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncBufReadExt;
    let mut frame = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Err(std::io::Error::other("the frame is incomplete"));
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let count = end.map_or(available.len(), |index| index + 1);
        if frame.len() + count > MAX_FRAME {
            return Err(std::io::Error::other("the frame is too large"));
        }
        frame.extend_from_slice(&available[..count]);
        reader.consume(count);
        if end.is_some() {
            return Ok(frame);
        }
    }
}

/// The delegation socket in `root`, where a path too long for a Unix socket
/// is shortened as the server shortens it.
#[cfg(unix)]
pub fn socket(root: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let path = root.join("delegation.sock");
    if path.as_os_str().as_bytes().len() < 104 {
        return path;
    }
    let mut hash = 0x6c62272e07bb014262b821756295c58du128;
    for byte in root.as_os_str().as_bytes() {
        hash = (hash ^ u128::from(*byte)).wrapping_mul(0x1000000000000000000013b);
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/adroit-{uid}/d{hash:032x}.sock"))
}

#[cfg(unix)]
async fn connect(socket: &Path) -> std::io::Result<tokio::net::UnixStream> {
    let until = tokio::time::Instant::now() + REPLACING;
    loop {
        match tokio::net::UnixStream::connect(socket).await {
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) && tokio::time::Instant::now() < until =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            connected => return connected,
        }
    }
}

#[cfg(not(unix))]
pub fn socket(root: &Path) -> PathBuf {
    root.join("delegation.sock")
}

#[cfg(not(unix))]
async fn connect(_: &Path) -> std::io::Result<tokio::io::DuplexStream> {
    let _ = REPLACING;
    Err(std::io::Error::other(
        "a session's delegation socket is a Unix socket, which this system lacks",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_acts_as_a_session_only_where_both_its_marks_are_set() {
        fn vars(
            token: Option<&'static str>,
            root: Option<&'static str>,
        ) -> impl Fn(&str) -> Option<String> {
            move |name| match name {
                TOKEN_ENV => token.map(String::from),
                ROOT_ENV => root.map(String::from),
                _ => None,
            }
        }
        assert_eq!(
            Acting::of(vars(Some("t"), Some("/state/delegation"))),
            Some(Acting {
                credential: "t".into(),
                root: "/state/delegation".into(),
            })
        );
        assert_eq!(Acting::of(vars(Some("t"), None)), None);
        assert_eq!(Acting::of(vars(None, Some("/r"))), None);
        assert_eq!(Acting::of(vars(Some(""), Some("/r"))), None);
    }

    #[test]
    fn a_start_is_asked_in_the_shape_the_server_reads() {
        let command = Command::StartSession(StartSession {
            prompt: "go".into(),
            dir: Some("/repo".into()),
            worktree: true,
            base: None,
            agent: Some(Agent::Codex),
            profile: None,
            model: None,
            permissions: Some(AgentPermissions::ReadOnly),
            name: None,
            background: false,
        });
        let written = serde_json::to_value(&command).unwrap();
        assert_eq!(written["op"], "start_session");
        assert_eq!(written["prompt"], "go");
        assert_eq!(written["agent"], "codex");
        assert_eq!(
            serde_json::to_value(Command::Context).unwrap(),
            serde_json::json!({"op": "context"})
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_short_root_keeps_its_socket_and_a_long_one_is_shortened() {
        assert_eq!(
            socket(Path::new("/state/delegation")),
            Path::new("/state/delegation/delegation.sock")
        );
        let long = socket(&Path::new("/").join("x".repeat(120)));
        assert!(long.starts_with("/tmp"), "{}", long.display());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_s_ask_is_answered_on_its_delegation_socket() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let listener = tokio::net::UnixListener::bind(socket(dir.path())).unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = tokio::io::split(stream);
            let mut line = String::new();
            BufReader::new(read).read_line(&mut line).await.unwrap();
            let asked: Value = serde_json::from_str(&line).unwrap();
            let id = SessionId::new();
            let answer = serde_json::json!({"version": 1, "result": {"Ok": {"id": id}}});
            write
                .write_all(format!("{answer}\n").as_bytes())
                .await
                .unwrap();
            (asked, id)
        });
        let acting = Acting {
            credential: "secret".into(),
            root: dir.path().into(),
        };
        let caller: Caller = acting.ask_for(Command::Context).await.unwrap();
        let (asked, id) = server.await.unwrap();
        assert_eq!(caller.id, id);
        assert_eq!(asked["credential"], "secret");
        assert_eq!(asked["command"]["op"], "context");
    }
}
