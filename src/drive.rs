//! Sessions driven through their agents' own protocols, on a link's
//! `session/<id>` stream: started, prompted, interrupted, answered, followed
//! event by event, and opened in the agent's own TUI.

use std::collections::HashMap;
use std::time::Duration;

use adroit_link::{Connection as Link, Stream};
use adroit_model::Agent;
use adroit_protocol::{
    Content, Delivery, EventKind, Question, Reply, Role, SessionEvent, SessionReply,
    SessionRequest, SessionSummary, SessionsReply,
};

use crate::work::{Unanswered, random_id};

pub mod command;

pub const USAGE: &str = "usage: adroit [--env <name>] drive start --agent codex|claude|pi|opencode --dir <dir> [--model <model>] [--resume <conversation>] [--name <name>] [--permission-mode <mode>] [--id <id>]
       adroit [--env <name>] drive list [--json]
       adroit [--env <name>] drive send <id> [--steer|--follow-up] [-- <prompt>…]
       adroit [--env <name>] drive interrupt <id>
       adroit [--env <name>] drive answer <id> <ask> allow [--always] | deny [--reason <text>] | choose <n>… | text [<text>…]
       adroit [--env <name>] drive events <id> [--from <seq>] [--follow] [--json]
       adroit [--env <name>] drive tui <id> [--json]
       adroit [--env <name>] drive stop <id>";

/// How long the server is given to answer a request.
const ANSWERS_IN: Duration = Duration::from_secs(30);

/// What `adroit drive` was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    Start {
        session: Option<String>,
        agent: Agent,
        dir: String,
        model: Option<String>,
        resume: Option<String>,
        name: Option<String>,
        permission_mode: Option<String>,
    },
    /// Every session the server drives.
    List {
        json: bool,
    },
    /// A prompt; read from standard input when none is given.
    Send {
        session: String,
        text: Option<String>,
        delivery: Option<Delivery>,
    },
    Interrupt {
        session: String,
    },
    /// An answer; a text one is read from standard input when none is given.
    Answer {
        session: String,
        ask: String,
        reply: Option<Reply>,
    },
    /// What the log holds from `from` on; with `follow`, then each event as
    /// it happens.
    Events {
        session: String,
        from: u64,
        follow: bool,
        json: bool,
    },
    Tui {
        session: String,
        json: bool,
    },
    Stop {
        session: String,
    },
}

/// Whether `id` names a session's stream: not empty, and no `/` in it.
pub fn is_session(id: &str) -> bool {
    !id.is_empty() && !id.contains('/')
}

fn agent_named(name: &str) -> Option<Agent> {
    Agent::ALL.into_iter().find(|agent| agent.key() == name)
}

/// What `args`, the words after `adroit drive`, ask; why not, when they ask
/// nothing it does.
pub fn parse(args: &[String]) -> Result<Asked, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let session = |id: &str| {
        is_session(id)
            .then(|| id.to_string())
            .ok_or_else(|| format!("{id:?} names no session: an id has no `/`"))
    };
    let asked = match words.as_slice() {
        ["start", rest @ ..] => start(rest)?,
        ["list"] => Asked::List { json: false },
        ["list", "--json"] => Asked::List { json: true },
        ["send", id, rest @ ..] => {
            let (delivery, text) = match rest {
                ["--steer", text @ ..] => (Some(Delivery::Steer), text),
                ["--follow-up", text @ ..] => (Some(Delivery::FollowUp), text),
                text => (None, text),
            };
            let text = match text {
                [] => None,
                ["--", words @ ..] if !words.is_empty() => Some(words.join(" ")),
                _ => return Err(USAGE.into()),
            };
            Asked::Send {
                session: session(id)?,
                text,
                delivery,
            }
        }
        ["interrupt", id] => Asked::Interrupt {
            session: session(id)?,
        },
        ["answer", id, ask, reply @ ..] => Asked::Answer {
            session: session(id)?,
            ask: ask.to_string(),
            reply: reply_of(reply)?,
        },
        ["events", id, rest @ ..] => {
            let (mut from, mut follow, mut json) = (1, false, false);
            let mut rest = rest;
            loop {
                rest = match rest {
                    [] => break,
                    ["--json", more @ ..] => {
                        json = true;
                        more
                    }
                    ["--follow", more @ ..] => {
                        follow = true;
                        more
                    }
                    ["--from", seq, more @ ..] => {
                        from = seq
                            .parse()
                            .ok()
                            .filter(|seq| *seq >= 1)
                            .ok_or("--from takes the number of an event, from 1")?;
                        more
                    }
                    _ => return Err(USAGE.into()),
                };
            }
            Asked::Events {
                session: session(id)?,
                from,
                follow,
                json,
            }
        }
        ["tui", id] => Asked::Tui {
            session: session(id)?,
            json: false,
        },
        ["tui", id, "--json"] => Asked::Tui {
            session: session(id)?,
            json: true,
        },
        ["stop", id] => Asked::Stop {
            session: session(id)?,
        },
        _ => return Err(USAGE.into()),
    };
    Ok(asked)
}

fn start(mut rest: &[&str]) -> Result<Asked, String> {
    let (mut session, mut agent, mut dir) = (None, None, None);
    let (mut model, mut resume, mut name, mut permission_mode) = (None, None, None, None);
    while let [flag, value, more @ ..] = rest {
        let slot = match *flag {
            "--id" => &mut session,
            "--agent" => &mut agent,
            "--dir" => &mut dir,
            "--model" => &mut model,
            "--resume" => &mut resume,
            "--name" => &mut name,
            "--permission-mode" => &mut permission_mode,
            _ => return Err(USAGE.into()),
        };
        if slot.replace(value.to_string()).is_some() {
            return Err(format!("{flag} is given once"));
        }
        rest = more;
    }
    if !rest.is_empty() {
        return Err(USAGE.into());
    }
    let agent = agent.ok_or("--agent names the agent the session runs")?;
    let agent = agent_named(&agent).ok_or_else(|| {
        format!("no agent is named {agent:?}: it is one of codex, claude, pi, opencode")
    })?;
    if let Some(id) = session.as_deref().filter(|id| !is_session(id)) {
        return Err(format!("{id:?} names no session: an id has no `/`"));
    }
    Ok(Asked::Start {
        session,
        agent,
        dir: dir.ok_or("--dir names the folder the session works in")?,
        model,
        resume,
        name,
        permission_mode,
    })
}

fn reply_of(words: &[&str]) -> Result<Option<Reply>, String> {
    Ok(Some(match words {
        ["allow"] => Reply::Allow { always: false },
        ["allow", "--always"] => Reply::Allow { always: true },
        ["deny"] => Reply::Deny { reason: None },
        ["deny", "--reason", reason] => Reply::Deny {
            reason: Some(reason.to_string()),
        },
        ["choose", indices @ ..] if !indices.is_empty() => Reply::Chosen {
            indices: indices
                .iter()
                .map(|index| index.parse())
                .collect::<Result<_, _>>()
                .map_err(|_| "choose takes the options' numbers, from 0")?,
        },
        ["text"] => return Ok(None),
        ["text", text @ ..] => Reply::Text {
            text: text.join(" "),
        },
        _ => return Err(USAGE.into()),
    }))
}

/// A new session's id, when none is named.
pub fn new_session() -> String {
    adroit_model::SessionId::new().to_string()
}

fn sent(error: impl std::fmt::Display) -> Unanswered {
    Unanswered::Failed(format!("the session's stream broke: {error}"))
}

/// The session `session`'s stream on `link`.
pub fn open(link: &Link, session: &str) -> Result<Stream, Unanswered> {
    link.open(format!("session/{session}"))
        .map_err(|e| Unanswered::Failed(format!("the server took no session stream: {e}")))
}

/// What the server answers `request` with on `stream`: a done, or the command
/// that opens a TUI. A request is sent once under its id, so one whose answer
/// was lost may have been carried out, and is not sent again.
pub async fn asked(
    stream: &mut Stream,
    request: SessionRequest,
) -> Result<SessionReply, Unanswered> {
    let id = match &request {
        SessionRequest::Start { id, .. }
        | SessionRequest::Stop { id }
        | SessionRequest::Prompt { id, .. }
        | SessionRequest::Interrupt { id }
        | SessionRequest::Answer { id, .. }
        | SessionRequest::Tui { id } => id.clone(),
        SessionRequest::Subscribe { .. } => {
            return Err(Unanswered::Failed(
                "a subscription is followed, not answered".into(),
            ));
        }
    };
    let message = serde_json::to_vec(&request).map_err(|e| Unanswered::Failed(e.to_string()))?;
    stream.send(message).await.map_err(sent)?;
    let lost = |why: &str| {
        Unanswered::Unknown(format!(
            "{why}; whether the session did as asked is unknown, and it was not asked again"
        ))
    };
    let answer = async {
        loop {
            let Some(message) = stream.recv().await.map_err(|_| lost("the link broke"))? else {
                return Err(lost("the server ended the session's stream"));
            };
            match serde_json::from_slice::<SessionReply>(&message) {
                Ok(SessionReply::Failed { id: of, error }) if of == id || of.is_empty() => {
                    return Err(Unanswered::Failed(error));
                }
                Ok(reply @ (SessionReply::Done { .. } | SessionReply::Tui { .. }))
                    if reply_id(&reply) == Some(&id) =>
                {
                    return Ok(reply);
                }
                _ => continue,
            }
        }
    };
    tokio::time::timeout(ANSWERS_IN, answer)
        .await
        .unwrap_or_else(|_| Err(lost("the server did not answer in time")))
}

fn reply_id(reply: &SessionReply) -> Option<&String> {
    match reply {
        SessionReply::Done { id }
        | SessionReply::Tui { id, .. }
        | SessionReply::Failed { id, .. } => Some(id),
        _ => None,
    }
}

/// `asked`, for `request` made by `make` under a new id.
pub async fn request(
    link: &Link,
    session: &str,
    make: impl FnOnce(String) -> SessionRequest,
) -> Result<SessionReply, Unanswered> {
    let mut stream = open(link, session)?;
    let id = random_id().map_err(Unanswered::Failed)?;
    asked(&mut stream, make(id)).await
}

/// Each reply about the session's log from `from` on handed to `each`, up to
/// where the log has caught up; with `keep`, then each event as it happens,
/// until the server ends the stream.
pub async fn follow(
    link: &Link,
    session: &str,
    from: u64,
    keep: bool,
    mut each: impl FnMut(&SessionReply),
) -> Result<(), Unanswered> {
    let mut stream = open(link, session)?;
    let subscribe = serde_json::to_vec(&SessionRequest::Subscribe { from })
        .map_err(|e| Unanswered::Failed(e.to_string()))?;
    stream.send(subscribe).await.map_err(sent)?;
    while let Some(message) = stream.recv().await.map_err(sent)? {
        let reply = match serde_json::from_slice::<SessionReply>(&message) {
            Ok(
                reply @ (SessionReply::Event(_)
                | SessionReply::Truncated { .. }
                | SessionReply::CaughtUp { .. }),
            ) => reply,
            _ => continue,
        };
        each(&reply);
        if !keep && matches!(reply, SessionReply::CaughtUp { .. }) {
            break;
        }
    }
    Ok(())
}

/// Every session the server behind `link` drives, as its sessions stream
/// lists them first.
pub async fn listed(link: &Link) -> Result<Vec<SessionSummary>, Unanswered> {
    let mut stream = link
        .open("sessions")
        .map_err(|e| Unanswered::Failed(format!("the server took no sessions stream: {e}")))?;
    let answer = async {
        while let Some(message) = stream.recv().await.map_err(sent)? {
            if let Ok(SessionsReply::Listed { sessions }) = serde_json::from_slice(&message) {
                return Ok(sessions);
            }
        }
        Err(Unanswered::Failed(
            "the server ended the sessions stream before it listed them".into(),
        ))
    };
    let sessions = tokio::time::timeout(ANSWERS_IN, answer)
        .await
        .unwrap_or_else(|_| {
            Err(Unanswered::Failed(
                "the server did not answer in time".into(),
            ))
        });
    stream.finish();
    sessions
}

/// `sessions` as lines a person reads: each one's id, agent, how it stands,
/// the number of its last event, its folder and its name.
pub fn rows(sessions: &[SessionSummary]) -> String {
    sessions
        .iter()
        .map(|session| {
            let stands = match (session.running, session.waiting, session.working) {
                (false, _, _) => "stopped",
                (true, true, _) => "waiting",
                (true, false, true) => "working",
                (true, false, false) => "idle",
            };
            let mut row = format!(
                "{}\t{}\t{stands}\t{}\t{}",
                session.id, session.agent, session.last, session.dir
            );
            if let Some(name) = &session.name {
                row.push('\t');
                row.push_str(name);
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A message as its deltas have built it so far.
#[derive(Debug, Default)]
struct Building {
    role: Option<Role>,
    thinking: String,
    text: String,
}

/// Tells a session's log as lines of text a person reads: a message once it
/// ends, whole, and every other event as it comes.
#[derive(Debug, Default)]
pub struct Teller {
    messages: HashMap<String, Building>,
}

impl Teller {
    /// `reply` as a line, each after the number of the event it ends at; none
    /// for what says nothing on its own yet, as a message's delta.
    pub fn tell(&mut self, reply: &SessionReply) -> Option<String> {
        let event = match reply {
            SessionReply::Event(event) => event,
            SessionReply::Truncated { first } => {
                return Some(format!("… the log holds events from {first} on"));
            }
            _ => return None,
        };
        let SessionEvent { seq, kind, .. } = event;
        let text = match kind {
            EventKind::MessageStarted { message, role } => {
                self.messages.entry(message.clone()).or_default().role = Some(*role);
                return None;
            }
            EventKind::MessageDelta { message, content } => {
                let building = self.messages.entry(message.clone()).or_default();
                match content {
                    Content::Text { text } => building.text.push_str(text),
                    Content::Thinking { text } => building.thinking.push_str(text),
                    Content::Image { media_type, .. } => {
                        building.text.push_str(&format!("(image {media_type})"))
                    }
                }
                return None;
            }
            EventKind::MessageEnded { message } => {
                let built = self.messages.remove(message)?;
                let who = match built.role {
                    Some(Role::User) => "user: ",
                    Some(Role::Assistant) => "agent: ",
                    None => "",
                };
                let thinking = match built.thinking.is_empty() {
                    true => String::new(),
                    false => format!("(thinking) {}\n{seq}\t", built.thinking),
                };
                if built.text.is_empty() && thinking.is_empty() {
                    return None;
                }
                format!("{thinking}{who}{}", built.text)
            }
            kind => told(kind)?,
        };
        Some(format!("{seq}\t{text}"))
    }
}

/// An event that is not part of a message, as a person reads it.
fn told(kind: &EventKind) -> Option<String> {
    let text = match kind {
        EventKind::TurnStarted { .. } => "turn started".into(),
        EventKind::TurnEnded { .. } => "turn ended".into(),
        EventKind::TurnInterrupted { .. } => "turn interrupted".into(),
        EventKind::TurnFailed { error, .. } => format!("turn failed: {error}"),
        EventKind::MessageStarted { .. }
        | EventKind::MessageDelta { .. }
        | EventKind::MessageEnded { .. } => return None,
        EventKind::ToolCalled { name, input, .. } => format!("tool {name} {input}"),
        EventKind::ToolFinished { failed, diffs, .. } => {
            let changed: Vec<_> = diffs.iter().map(|diff| diff.path.as_str()).collect();
            let outcome = if *failed {
                "tool failed"
            } else {
                "tool finished"
            };
            match changed.is_empty() {
                true => outcome.into(),
                false => format!("{outcome}, changing {}", changed.join(", ")),
            }
        }
        EventKind::Asked { ask, question } => match question {
            Question::Permission { tool, summary } => {
                format!("asks {ask}: may it run {tool}? {summary}")
            }
            Question::Choice {
                prompt, options, ..
            } => {
                let options: Vec<_> = options
                    .iter()
                    .enumerate()
                    .map(|(at, option)| format!("[{at}] {option}"))
                    .collect();
                format!("asks {ask}: {prompt} {}", options.join(" "))
            }
            Question::Input { prompt } => format!("asks {ask}: {prompt}"),
        },
        EventKind::AskClosed { ask, .. } => format!("{ask} closed"),
        EventKind::Plan { items, .. } => {
            let items: Vec<_> = items
                .iter()
                .map(|item| format!("{:?} {}", item.status, item.title))
                .collect();
            format!("plan: {}", items.join("; "))
        }
        EventKind::Queued { id, text, .. } => format!("queued {id}: {text}"),
        EventKind::Dequeued { id } => format!("dequeued {id}"),
        EventKind::Meta {
            model,
            conversation,
            ..
        } => format!(
            "meta: model {}, conversation {}",
            model.as_deref().unwrap_or("-"),
            conversation.as_deref().unwrap_or("-")
        ),
        EventKind::Other { agent, raw } => format!("{agent}: {raw}"),
    };
    Some(text)
}

/// `command` written so a POSIX shell runs it as these words.
pub fn shell_words(command: &[String]) -> String {
    command
        .iter()
        .map(|word| {
            let plain = !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c));
            match plain {
                true => word.clone(),
                false => format!("'{}'", word.replace('\'', r"'\''")),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn each_session_is_listed_on_a_line_with_how_it_stands() {
        let session = |id: &str, running, working, waiting, name: Option<&str>| SessionSummary {
            id: id.into(),
            agent: "codex".into(),
            dir: "/w".into(),
            name: name.map(Into::into),
            conversation: None,
            running,
            working,
            waiting,
            last: 9,
            ..SessionSummary::default()
        };
        assert_eq!(
            rows(&[
                session("a", true, true, true, Some("api")),
                session("b", true, true, false, None),
                session("c", true, false, false, None),
                session("d", false, false, false, None),
            ]),
            "a\tcodex\twaiting\t9\t/w\tapi\nb\tcodex\tworking\t9\t/w\nc\tcodex\tidle\t9\t/w\nd\tcodex\tstopped\t9\t/w"
        );
    }

    #[test]
    fn a_start_names_its_agent_and_folder() {
        assert_eq!(
            parse(&args(&[
                "start", "--agent", "codex", "--dir", "/w", "--model", "gpt-5.5", "--name", "api"
            ])),
            Ok(Asked::Start {
                session: None,
                agent: Agent::Codex,
                dir: "/w".into(),
                model: Some("gpt-5.5".into()),
                resume: None,
                name: Some("api".into()),
                permission_mode: None,
            })
        );
        assert_eq!(
            parse(&args(&[
                "start",
                "--agent",
                "claude",
                "--dir",
                "/w",
                "--permission-mode",
                "acceptEdits"
            ])),
            Ok(Asked::Start {
                session: None,
                agent: Agent::Claude,
                dir: "/w".into(),
                model: None,
                resume: None,
                name: None,
                permission_mode: Some("acceptEdits".into()),
            })
        );
        assert!(parse(&args(&["start", "--dir", "/w"])).is_err());
        assert!(parse(&args(&["start", "--agent", "codex"])).is_err());
        assert!(parse(&args(&["start", "--agent", "gemini", "--dir", "/w"])).is_err());
        assert!(
            parse(&args(&[
                "start", "--agent", "pi", "--agent", "pi", "--dir", "/w"
            ]))
            .is_err()
        );
        assert!(
            parse(&args(&[
                "start", "--agent", "pi", "--dir", "/w", "--id", "a/b"
            ]))
            .is_err()
        );
    }

    #[test]
    fn a_prompt_is_given_after_a_double_dash_or_read_from_standard_input() {
        assert_eq!(
            parse(&args(&["send", "s", "--steer", "--", "and", "the", "docs"])),
            Ok(Asked::Send {
                session: "s".into(),
                text: Some("and the docs".into()),
                delivery: Some(Delivery::Steer),
            })
        );
        assert_eq!(
            parse(&args(&["send", "s"])),
            Ok(Asked::Send {
                session: "s".into(),
                text: None,
                delivery: None,
            })
        );
        assert!(parse(&args(&["send", "s", "loose"])).is_err());
        assert!(parse(&args(&["send", "s", "--"])).is_err());
    }

    #[test]
    fn an_answer_is_written_as_the_reply_it_gives() {
        let answer = |words: &[&str]| match parse(&args(words)) {
            Ok(Asked::Answer { reply, .. }) => Ok(reply),
            other => Err(format!("{other:?}")),
        };
        assert_eq!(
            answer(&["answer", "s", "a1", "allow", "--always"]),
            Ok(Some(Reply::Allow { always: true }))
        );
        assert_eq!(
            answer(&["answer", "s", "a1", "deny", "--reason", "not now"]),
            Ok(Some(Reply::Deny {
                reason: Some("not now".into())
            }))
        );
        assert_eq!(
            answer(&["answer", "s", "a2", "choose", "0", "2"]),
            Ok(Some(Reply::Chosen {
                indices: vec![0, 2]
            }))
        );
        assert_eq!(answer(&["answer", "s", "a3", "text"]), Ok(None));
        assert!(answer(&["answer", "s", "a2", "choose", "one"]).is_err());
        assert!(answer(&["answer", "s", "a2"]).is_err());
    }

    #[test]
    fn events_are_followed_from_a_number_of_the_log() {
        assert_eq!(
            parse(&args(&["events", "s", "--from", "40", "--json"])),
            Ok(Asked::Events {
                session: "s".into(),
                from: 40,
                follow: false,
                json: true,
            })
        );
        assert!(parse(&args(&["events", "s", "--from", "0"])).is_err());
        assert!(parse(&args(&["events", "s", "--from"])).is_err());
    }

    #[test]
    fn a_tui_command_is_written_as_a_shell_runs_it() {
        assert_eq!(
            shell_words(&args(&["claude", "--resume", "5f1c-session"])),
            "claude --resume 5f1c-session"
        );
        assert_eq!(
            shell_words(&args(&["/Program Files/pi", "it's", ""])),
            r"'/Program Files/pi' 'it'\''s' ''"
        );
    }

    fn event(seq: u64, kind: EventKind) -> SessionReply {
        SessionReply::Event(SessionEvent { seq, at: 0, kind })
    }

    #[test]
    fn an_event_is_told_on_a_line_with_its_number() {
        let mut teller = Teller::default();
        assert_eq!(
            teller.tell(&event(
                12,
                EventKind::Asked {
                    ask: "a2".into(),
                    question: Question::Choice {
                        prompt: "Which branch?".into(),
                        options: vec!["main".into(), "dev".into()],
                        multiple: false,
                    },
                }
            )),
            Some("12\tasks a2: Which branch? [0] main [1] dev".into())
        );
        assert_eq!(
            teller.tell(&SessionReply::Truncated { first: 100 }),
            Some("… the log holds events from 100 on".into())
        );
    }

    #[test]
    fn a_message_is_told_whole_once_it_ends() {
        let mut teller = Teller::default();
        let delta = |seq, content| {
            event(
                seq,
                EventKind::MessageDelta {
                    message: "m".into(),
                    content,
                },
            )
        };
        let told: Vec<_> = [
            event(
                1,
                EventKind::MessageStarted {
                    message: "m".into(),
                    role: Role::Assistant,
                },
            ),
            delta(
                2,
                Content::Thinking {
                    text: "stale".into(),
                },
            ),
            delta(
                3,
                Content::Text {
                    text: "Read".into(),
                },
            ),
            delta(
                4,
                Content::Text {
                    text: "ing.".into(),
                },
            ),
            event(
                5,
                EventKind::MessageEnded {
                    message: "m".into(),
                },
            ),
        ]
        .iter()
        .map(|reply| teller.tell(reply))
        .collect();
        assert_eq!(
            told,
            [
                None,
                None,
                None,
                None,
                Some("5\t(thinking) stale\n5\tagent: Reading.".into())
            ]
        );
        assert_eq!(
            teller.tell(&event(
                6,
                EventKind::MessageEnded {
                    message: "m".into()
                }
            )),
            None
        );
    }
}
