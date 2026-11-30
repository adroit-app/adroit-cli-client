//! `adroit session …`: what it asks of the server's session streams, or of
//! the delegation socket of the session it runs in, and how it says what
//! came of it.

use std::io::Read;
use std::path::Path;

use adroit_link::Connection as Link;
use adroit_model::Agent;
use adroit_protocol::{PromptImage, Reply, SessionReply, SessionRequest, SessionSummary};
use base64::Engine as _;

use super::driven::{
    Stands, Teller, Watched, changed, follow, last_turns, listed, logged, new_session, request,
    rows, session_of, shell_words, stands, waited, watched,
};
use super::{Asked, Failure, Start, parse, permissions, prepared, printed};
use crate::cli::{Target, block_on, failed};
use crate::delegation::{self, Acting, Started};
use crate::work::Unanswered;

/// The exit status of a wait that timed out.
const TIMED_OUT: i32 = 3;

/// `adroit session <args>`, linked to `target`. Returns the process exit
/// code.
pub fn cli(args: &[String], target: &Target) -> i32 {
    let asked = match parse(args) {
        Ok(asked) => asked,
        Err(text) => {
            eprintln!("{text}");
            return 2;
        }
    };
    let acting = target.acting();
    if acting.is_some()
        && let Some(why) = asked.refused_to_a_session()
    {
        return failed(why, 1);
    }
    let done = match asked {
        Asked::Gone(why) => return failed(why, 2),
        Asked::Start(start) => {
            if let Some(why) = start.misplaced(acting.is_some()) {
                return failed(why, 2);
            }
            match acting {
                Some(acting) => return inside(start, acting),
                None => started(start, target),
            }
        }
        asked => done(asked, target),
    };
    match done {
        Ok(Said { text, code }) => {
            if !text.is_empty() {
                println!("{text}");
            }
            code
        }
        Err(unanswered) => failed(unanswered.text(), unanswered.code()),
    }
}

/// What a command prints, and the status it exits with.
struct Said {
    text: String,
    code: i32,
}

impl From<String> for Said {
    fn from(text: String) -> Self {
        Self { text, code: 0 }
    }
}

fn stdin() -> Result<String, Unanswered> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| Unanswered::Failed(format!("standard input could not be read: {e}")))?;
    let text = text.trim().to_string();
    match text.is_empty() {
        true => Err(Unanswered::Failed(
            "standard input held nothing to send".into(),
        )),
        false => Ok(text),
    }
}

/// The folder `dir` on the server: resolved from here on this machine's,
/// and named in full on another's.
fn folder(dir: &str, local: bool) -> Result<String, Unanswered> {
    if !local {
        return match dir.starts_with('/') || Path::new(dir).is_absolute() {
            true => Ok(dir.into()),
            false => Err(Unanswered::Failed(format!(
                "{dir:?} is not a full path: name the folder on the server from its root"
            ))),
        };
    }
    std::fs::canonicalize(dir)
        .map(|dir| dir.to_string_lossy().into_owned())
        .map_err(|e| Unanswered::Failed(format!("{dir}: {e}")))
}

fn json(value: &impl serde::Serialize) -> Result<String, Unanswered> {
    serde_json::to_string(value).map_err(|e| Unanswered::Failed(e.to_string()))
}

/// `unanswered`, said after `context`.
fn after(context: &str, unanswered: Unanswered) -> Unanswered {
    match unanswered {
        Unanswered::Failed(text) => Unanswered::Failed(format!("{context}: {text}")),
        Unanswered::Unknown(text) => Unanswered::Unknown(format!("{context}: {text}")),
    }
}

/// `adroit session start` asked of the server: a session driven by its
/// agent's protocol, started and then given its prompt.
fn started(start: Start, target: &Target) -> Result<Said, Unanswered> {
    let prompt = match start.prompt.clone() {
        Some(prompt) => prompt.trim().to_string(),
        None => stdin().map_err(|_| Unanswered::Failed("the prompt is empty".into()))?,
    };
    if prompt.is_empty() {
        return Err(Unanswered::Failed("the prompt is empty".into()));
    }
    let local = target.local();
    let dir = match &start.dir {
        Some(dir) => folder(&dir.to_string_lossy(), local)?,
        None if start.scratch => String::new(),
        None if local => folder(".", true)?,
        None => {
            return Err(Unanswered::Failed(
                "--dir names the folder on the server, from its root, that the session works in"
                    .into(),
            ));
        }
    };
    let permissions = std::env::current_dir()
        .map_err(|e| Failure::Run(e.to_string()))
        .and_then(|cwd| permissions(&start, &cwd))
        .map_err(|(Failure::Asked(text) | Failure::Run(text))| Unanswered::Failed(text))?;
    let agent = start.agent.unwrap_or(Agent::Claude).key().to_string();
    let session = start.id.unwrap_or_else(new_session);
    let told = serde_json::json!({
        "id": session,
        "agent": agent,
        "dir": dir,
        "name": start.name,
    });
    target.linked(|link| {
        let session = session.clone();
        async move {
            request(&link, &session, |id| SessionRequest::Start {
                id,
                agent,
                dir,
                model: start.model,
                resume: None,
                name: start.name,
                permission_mode: start.permission_mode,
                profile: start.profile.map(String::from),
                permissions,
                scratch: start.scratch,
            })
            .await?;
            prompted(&link, &session, prompt)
                .await
                .map_err(|unanswered| {
                    after(&format!("{session} started, but its prompt"), unanswered)
                })
        }
    })?;
    Ok(match start.json {
        true => told.to_string(),
        false => session,
    }
    .into())
}

async fn prompted(link: &Link, session: &str, text: String) -> Result<SessionReply, Unanswered> {
    request(link, session, |id| SessionRequest::Prompt {
        id,
        text,
        delivery: None,
        images: Vec::new(),
    })
    .await
}

/// `adroit session start` asked of the delegation socket of the session
/// this runs in, which opens the new one beside it.
fn inside(asked: Start, acting: Acting) -> i32 {
    let input = match &asked.prompt {
        Some(_) => None,
        None => {
            let mut prompt = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut prompt) {
                return failed(format!("cannot read the prompt: {e}"), 1);
            }
            Some(prompt)
        }
    };
    let json = asked.json;
    let started = std::env::current_dir()
        .map_err(|e| Failure::Run(e.to_string()))
        .and_then(|cwd| prepared(asked, input, &cwd))
        .and_then(|prepared| {
            let command = delegation::Command::StartSession(delegation::StartSession {
                prompt: prepared.prompt,
                dir: Some(prepared.dir),
                worktree: prepared.asked.worktree,
                base: prepared.asked.base,
                agent: prepared.asked.agent,
                profile: prepared.asked.profile,
                model: prepared.asked.model,
                permissions: prepared.asked.permissions,
                name: prepared.asked.name,
                background: prepared.asked.background,
            });
            block_on(async { acting.ask_for::<Started>(command).await }).map_err(Failure::Run)
        });
    match started {
        Ok(started) => {
            println!("{}", printed(&started, json));
            0
        }
        Err(Failure::Asked(text)) => failed(text, 2),
        Err(Failure::Run(text)) => failed(text, 1),
    }
}

/// What `session` is asked by `make` under a new id, once it is found by
/// its id, code or name; nothing is printed of it.
fn steered(
    target: &Target,
    session: String,
    make: impl FnOnce(String) -> SessionRequest,
) -> Result<Said, Unanswered> {
    target.linked(|link| async move {
        let found = session_of(&link, &session).await?;
        request(&link, &found.id, make).await
    })?;
    Ok(String::new().into())
}

fn done(asked: Asked, target: &Target) -> Result<Said, Unanswered> {
    let local = target.local();
    match asked {
        Asked::Start(_) | Asked::Gone(_) => unreachable!("asked of the command line itself"),
        Asked::List { dir, ended, json } => {
            let dir = dir.map(|dir| folder(&dir, local)).transpose()?;
            let sessions: Vec<SessionSummary> = target
                .linked(|link| async move { listed(&link).await })?
                .into_iter()
                .filter(|session| ended || session.running)
                .filter(|session| dir.as_ref().is_none_or(|dir| session.dir == *dir))
                .collect();
            Ok(match json {
                true => self::json(&sessions)?,
                false => rows(&sessions),
            }
            .into())
        }
        Asked::Show {
            session,
            turns,
            json,
        } => {
            let (found, log) = target.linked(|link| async move {
                let found = session_of(&link, &session).await?;
                let log = logged(&link, &found.id).await?;
                Ok((found, log))
            })?;
            let told = last_turns(&log, turns);
            Ok(match json {
                true => serde_json::json!({ "session": found, "events": told }).to_string(),
                false => {
                    let mut teller = Teller::default();
                    std::iter::once(rows(std::slice::from_ref(&found)))
                        .chain(told.iter().filter_map(|reply| teller.tell(reply)))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            .into())
        }
        Asked::Send {
            session,
            text,
            delivery,
            images,
        } => {
            let images = images
                .iter()
                .map(|path| image(path))
                .collect::<Result<_, _>>()?;
            let text = match text {
                Some(text) => text,
                None => stdin()?,
            };
            steered(target, session, |id| SessionRequest::Prompt {
                id,
                text,
                delivery,
                images,
            })
        }
        Asked::Wait {
            session,
            timeout,
            json,
        } => {
            let (found, stood) = target.linked(|link| async move {
                let found = session_of(&link, &session).await?;
                let stood = waited(&link, &found, timeout).await?;
                Ok((found, stood))
            })?;
            let text = match json {
                true => serde_json::json!({ "id": found.id, "stands": stood.word() }).to_string(),
                false => stood.word().to_string(),
            };
            Ok(Said {
                text,
                code: match stood {
                    Stands::Working => TIMED_OUT,
                    _ => 0,
                },
            })
        }
        Asked::Watch { once } => {
            target.linked(|link| async move {
                watched(&link, once, |watched| {
                    let line = match watched {
                        Watched::Stands(session) => serde_json::to_string(session),
                        Watched::Removed(id) => {
                            serde_json::to_string(&serde_json::json!({ "id": id, "removed": true }))
                        }
                    };
                    line.is_ok_and(|line| writeln_out(&line))
                })
                .await
            })?;
            Ok(String::new().into())
        }
        Asked::Events {
            session,
            from,
            follow: keep,
            json,
        } => {
            let mut teller = Teller::default();
            target.linked(|link| async move {
                let found = session_of(&link, &session).await?;
                follow(&link, &found.id, from, keep, |reply| {
                    let line = match json {
                        true => serde_json::to_string(reply).ok(),
                        false => teller.tell(reply),
                    };
                    line.is_none_or(|line| writeln_out(&line))
                })
                .await
            })?;
            Ok(String::new().into())
        }
        Asked::Answer {
            session,
            ask,
            reply,
        } => {
            let reply = match reply {
                Some(reply) => reply,
                None => Reply::Text { text: stdin()? },
            };
            steered(target, session, |id| SessionRequest::Answer {
                id,
                ask,
                reply,
            })
        }
        Asked::Interrupt { session } => {
            steered(target, session, |id| SessionRequest::Interrupt { id })
        }
        Asked::End { session } => steered(target, session, |id| SessionRequest::Stop { id }),
        Asked::Rename { session, name } => {
            steered(target, session, |id| SessionRequest::Rename { id, name })
        }
        Asked::Forget { session } => steered(target, session, |id| SessionRequest::Forget { id }),
        Asked::Resume { session, text } => {
            target.linked(|link| async move {
                let found = session_of(&link, &session).await?;
                if stands(&found) != Stands::Stopped {
                    return Err(Unanswered::Failed(format!(
                        "{session} runs: only a session that ended is resumed"
                    )));
                }
                request(&link, &found.id, |id| SessionRequest::Start {
                    id,
                    agent: found.agent.clone(),
                    dir: found.dir.clone(),
                    model: None,
                    resume: found.conversation.clone(),
                    name: None,
                    permission_mode: None,
                    profile: None,
                    permissions: None,
                    scratch: false,
                })
                .await?;
                match text {
                    Some(text) => prompted(&link, &found.id, text)
                        .await
                        .map_err(|unanswered| after("resumed, but its prompt", unanswered)),
                    None => Ok(SessionReply::Done { id: String::new() }),
                }
            })?;
            Ok(String::new().into())
        }
        Asked::Tui { session, json } => {
            let reply = target.linked(|link| async move {
                let found = session_of(&link, &session).await?;
                request(&link, &found.id, |id| SessionRequest::Tui { id }).await
            })?;
            let SessionReply::Tui { dir, command, .. } = reply else {
                return Err(Unanswered::Failed(format!("the server answered {reply:?}")));
            };
            Ok(match json {
                true => serde_json::json!({ "dir": dir, "command": command }).to_string(),
                false => format!("cd {} && {}", shell_words(&[dir]), shell_words(&command)),
            }
            .into())
        }
        Asked::Changes { session, json } => {
            let log = target.linked(|link| async move {
                let found = session_of(&link, &session).await?;
                logged(&link, &found.id).await
            })?;
            let paths = changed(&log);
            Ok(match json {
                true => self::json(&paths)?,
                false => paths.join("\n"),
            }
            .into())
        }
    }
}

/// The image in the file at `path`, of a type its name says, to go with a
/// prompt.
fn image(path: &Path) -> Result<PromptImage, Unanswered> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let mime = match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        _ => {
            return Err(Unanswered::Failed(format!(
                "{}: an image goes with a prompt as png, jpeg, gif or webp, named by its extension",
                path.display()
            )));
        }
    };
    let bytes =
        std::fs::read(path).map_err(|e| Unanswered::Failed(format!("{}: {e}", path.display())))?;
    Ok(PromptImage {
        mime: mime.into(),
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// `line` written to standard output as it comes; whether it could be, so
/// a follow ends once what reads it goes.
fn writeln_out(line: &str) -> bool {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}").and_then(|()| out.flush()).is_ok()
}
