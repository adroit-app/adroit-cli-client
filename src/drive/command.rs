//! `adroit drive …`: what it asks of a session's stream, and how it says
//! what came of it.

use std::io::Read;
use std::path::Path;

use adroit_protocol::{Reply, SessionReply, SessionRequest};

use super::{Asked, Teller, follow, listed, new_session, parse, request, rows, shell_words};
use crate::cli::{Target, failed};
use crate::work::Unanswered;

/// `adroit drive <args>`. Returns the process exit code.
pub fn cli(args: &[String], target: &Target) -> i32 {
    let asked = match parse(args) {
        Ok(asked) => asked,
        Err(text) => {
            eprintln!("{text}");
            return 2;
        }
    };
    match done(asked, target) {
        Ok(text) => {
            if !text.is_empty() {
                println!("{text}");
            }
            0
        }
        Err(unanswered) => failed(unanswered.text(), unanswered.code()),
    }
}

fn stdin() -> Result<String, Unanswered> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| Unanswered::Failed(format!("standard input could not be read: {e}")))?;
    let text = text.trim_end_matches(['\n', '\r']).to_string();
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

fn done(asked: Asked, target: &Target) -> Result<String, Unanswered> {
    match asked {
        Asked::Start {
            session,
            agent,
            dir,
            model,
            resume,
            name,
            permission_mode,
        } => {
            let dir = folder(&dir, target.local())?;
            let session = session.unwrap_or_else(new_session);
            let agent = agent.key().to_string();
            target.linked(|link| {
                let session = session.clone();
                async move {
                    request(&link, &session, |id| SessionRequest::Start {
                        id,
                        agent,
                        dir,
                        model,
                        resume,
                        name,
                        permission_mode,
                    })
                    .await
                }
            })?;
            Ok(session)
        }
        Asked::List { json } => {
            let sessions = target.linked(|link| async move { listed(&link).await })?;
            Ok(match json {
                true => serde_json::to_string(&sessions)
                    .map_err(|e| Unanswered::Failed(e.to_string()))?,
                false => rows(&sessions),
            })
        }
        Asked::Send {
            session,
            text,
            delivery,
        } => {
            let text = match text {
                Some(text) => text,
                None => stdin()?,
            };
            target.linked(|link| async move {
                request(&link, &session, |id| SessionRequest::Prompt {
                    id,
                    text,
                    delivery,
                })
                .await
            })?;
            Ok(String::new())
        }
        Asked::Interrupt { session } => {
            target.linked(|link| async move {
                request(&link, &session, |id| SessionRequest::Interrupt { id }).await
            })?;
            Ok(String::new())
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
            target.linked(|link| async move {
                request(&link, &session, |id| SessionRequest::Answer {
                    id,
                    ask,
                    reply,
                })
                .await
            })?;
            Ok(String::new())
        }
        Asked::Stop { session } => {
            target.linked(|link| async move {
                request(&link, &session, |id| SessionRequest::Stop { id }).await
            })?;
            Ok(String::new())
        }
        Asked::Tui { session, json } => {
            let reply = target.linked(|link| async move {
                request(&link, &session, |id| SessionRequest::Tui { id }).await
            })?;
            let SessionReply::Tui { dir, command, .. } = reply else {
                return Err(Unanswered::Failed(format!("the server answered {reply:?}")));
            };
            Ok(match json {
                true => serde_json::json!({ "dir": dir, "command": command }).to_string(),
                false => format!("cd {} && {}", shell_words(&[dir]), shell_words(&command)),
            })
        }
        Asked::Events {
            session,
            from,
            follow: keep,
            json,
        } => {
            let mut teller = Teller::default();
            target.linked(|link| async move {
                follow(&link, &session, from, keep, |reply| {
                    let line = match json {
                        true => serde_json::to_string(reply).ok(),
                        false => teller.tell(reply),
                    };
                    if let Some(line) = line {
                        println!("{line}");
                    }
                })
                .await
            })?;
            Ok(String::new())
        }
    }
}
