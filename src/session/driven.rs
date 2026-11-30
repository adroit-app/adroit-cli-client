//! Sessions driven through their agents' own protocols, on a link's
//! `sessions` stream and each one's `session/<id>` stream: listed, found,
//! started, prompted, interrupted, answered, waited for, followed event by
//! event, and opened in the agent's own TUI.

use std::collections::HashMap;
use std::time::Duration;

use adroit_link::{Connection as Link, Stream};
use adroit_protocol::{
    Content, EventKind, Question, Role, SessionEvent, SessionReply, SessionRequest, SessionSummary,
    SessionsReply,
};

use crate::work::{Unanswered, random_id};

/// How long the server is given to answer a request.
const ANSWERS_IN: Duration = Duration::from_secs(30);
/// How long a session standing idle may take to begin the turn it was just
/// asked for: until then, standing idle does not say that turn has ended.
const TAKES_UP: Duration = Duration::from_secs(10);

/// Whether `id` may name a new session: a v4 UUID, written as the server
/// writes one, which its delegation knows the session by.
pub fn is_new_session(id: &str) -> bool {
    id.parse::<adroit_model::SessionId>().is_ok_and(|parsed| {
        parsed.to_string() == id
            && id.as_bytes()[14] == b'4'
            && matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b')
    })
}

/// Whether `id` names a session's stream: not empty, and no `/` in it.
pub fn is_session(id: &str) -> bool {
    !id.is_empty() && !id.contains('/')
}

/// How a session stands, as its listing says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stands {
    /// Its driver ended; a start brings it back.
    Stopped,
    /// Its agent asks something and waits for the answer.
    Waiting,
    Working,
    Idle,
}

impl Stands {
    pub fn word(self) -> &'static str {
        match self {
            Stands::Stopped => "stopped",
            Stands::Waiting => "waiting",
            Stands::Working => "working",
            Stands::Idle => "idle",
        }
    }
}

pub fn stands(session: &SessionSummary) -> Stands {
    match (session.running, session.waiting, session.working) {
        (false, _, _) => Stands::Stopped,
        (true, true, _) => Stands::Waiting,
        (true, false, true) => Stands::Working,
        (true, false, false) => Stands::Idle,
    }
}

/// The session `word` names among `sessions`: by its id, by its code, or by
/// a name no other has.
pub fn found<'a>(sessions: &'a [SessionSummary], word: &str) -> Result<&'a SessionSummary, String> {
    let by_id = sessions.iter().find(|session| session.id == word);
    let by_code = || {
        sessions
            .iter()
            .find(|session| session.code.as_deref() == Some(word))
    };
    if let Some(session) = by_id.or_else(by_code) {
        return Ok(session);
    }
    let named: Vec<_> = sessions
        .iter()
        .filter(|session| session.name.as_deref() == Some(word))
        .collect();
    match named.as_slice() {
        [session] => Ok(session),
        [] => Err(format!("no session is named {word}")),
        _ => Err(format!(
            "{} sessions are named {word}: name one by its id or its code",
            named.len()
        )),
    }
}

/// The session `word` names on the server behind `link`.
pub async fn session_of(link: &Link, word: &str) -> Result<SessionSummary, Unanswered> {
    let sessions = listed(link).await?;
    found(&sessions, word).cloned().map_err(Unanswered::Failed)
}

/// What the session's log holds now, as replies about it.
pub async fn logged(link: &Link, session: &str) -> Result<Vec<SessionReply>, Unanswered> {
    let mut log = Vec::new();
    follow(link, session, 1, false, |reply| {
        if !matches!(reply, SessionReply::CaughtUp { .. }) {
            log.push(reply.clone());
        }
        true
    })
    .await?;
    Ok(log)
}

/// The part of `log` that tells its last `turns` turns: from where the
/// earliest of them started, or all of it when it holds fewer.
pub fn last_turns(log: &[SessionReply], turns: usize) -> &[SessionReply] {
    let starts: Vec<usize> = log
        .iter()
        .enumerate()
        .filter(|(_, reply)| {
            matches!(
                reply,
                SessionReply::Event(SessionEvent {
                    kind: EventKind::TurnStarted { .. },
                    ..
                })
            )
        })
        .map(|(at, _)| at)
        .collect();
    let from = match starts.len().checked_sub(turns) {
        Some(earliest) => starts.get(earliest).copied().unwrap_or(log.len()),
        None => 0,
    };
    &log[from..]
}

/// Every file `log` says a tool changed, once each, in the order first changed.
pub fn changed(log: &[SessionReply]) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for reply in log {
        if let SessionReply::Event(SessionEvent {
            kind: EventKind::ToolFinished { diffs, .. },
            ..
        }) = reply
        {
            for diff in diffs {
                if !paths.contains(&diff.path) {
                    paths.push(diff.path.clone());
                }
            }
        }
    }
    paths
}

/// How a wait stands once `kind` happened: settled when a turn ends or the
/// agent asks something.
fn settles(kind: &EventKind) -> Option<Stands> {
    match kind {
        EventKind::TurnEnded { .. }
        | EventKind::TurnInterrupted { .. }
        | EventKind::TurnFailed { .. } => Some(Stands::Idle),
        EventKind::Asked { .. } => Some(Stands::Waiting),
        _ => None,
    }
}

/// How `session` stands once its turn has ended or its agent asks
/// something, or `Working` when it still works after `timeout`. A session
/// idle as listed is given a moment to begin the turn it was just asked for.
pub async fn waited(
    link: &Link,
    session: &SessionSummary,
    timeout: Duration,
) -> Result<Stands, Unanswered> {
    let now = tokio::time::Instant::now();
    let deadline = now + timeout;
    let mut working = match stands(session) {
        Stands::Stopped => return Ok(Stands::Stopped),
        Stands::Waiting => return Ok(Stands::Waiting),
        Stands::Working => true,
        Stands::Idle => false,
    };
    let mut stream = open(link, &session.id)?;
    let subscribe = serde_json::to_vec(&SessionRequest::Subscribe {
        from: session.last + 1,
    })
    .map_err(|e| Unanswered::Failed(e.to_string()))?;
    stream.send(subscribe).await.map_err(sent)?;
    loop {
        let limit = match working {
            true => deadline,
            false => deadline.min(now + TAKES_UP),
        };
        let Ok(message) = tokio::time::timeout_at(limit, stream.recv()).await else {
            return Ok(match working {
                true => Stands::Working,
                false => Stands::Idle,
            });
        };
        let Some(message) = message.map_err(sent)? else {
            return Err(Unanswered::Failed(
                "the server ended the session's stream".into(),
            ));
        };
        if let Ok(SessionReply::Event(event)) = serde_json::from_slice(&message) {
            if let EventKind::TurnStarted { .. } = event.kind {
                working = true;
            } else if let Some(settled) = settles(&event.kind) {
                return Ok(settled);
            }
        }
    }
}

/// What a watch is told of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watched<'a> {
    /// How it stands, as listed or as it changed.
    Stands(&'a SessionSummary),
    /// It was let go of, by its id: it is listed no longer.
    Removed(&'a str),
}

/// Each session the server behind `link` drives handed to `each`, as it is
/// listed first and then as it changes or is let go of, until the server ends
/// the stream or `each` says to stop; with `once`, only as listed first.
pub async fn watched(
    link: &Link,
    once: bool,
    mut each: impl FnMut(Watched<'_>) -> bool,
) -> Result<(), Unanswered> {
    let mut stream = link
        .open("sessions")
        .map_err(|e| Unanswered::Failed(format!("the server took no sessions stream: {e}")))?;
    while let Some(message) = stream.recv().await.map_err(sent)? {
        match serde_json::from_slice(&message) {
            Ok(SessionsReply::Listed { sessions }) => {
                if !sessions
                    .iter()
                    .all(|session| each(Watched::Stands(session)))
                    || once
                {
                    stream.finish();
                    return Ok(());
                }
            }
            Ok(SessionsReply::Changed { session }) => {
                if !each(Watched::Stands(&session)) {
                    stream.finish();
                    return Ok(());
                }
            }
            Ok(SessionsReply::Removed { id }) => {
                if !each(Watched::Removed(&id)) {
                    stream.finish();
                    return Ok(());
                }
            }
            Err(_) => continue,
        }
    }
    Err(Unanswered::Failed(
        "the server ended the sessions stream".into(),
    ))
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
        | SessionRequest::Rename { id, .. }
        | SessionRequest::Forget { id }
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
/// until the server ends the stream or `each` says to stop.
pub async fn follow(
    link: &Link,
    session: &str,
    from: u64,
    keep: bool,
    mut each: impl FnMut(&SessionReply) -> bool,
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
        if !each(&reply) || (!keep && matches!(reply, SessionReply::CaughtUp { .. })) {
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

/// `sessions` as lines a person reads: each one's id, its code (`-` until the
/// server gives it one), agent, how it stands, the number of its last event,
/// its folder and its name.
pub fn rows(sessions: &[SessionSummary]) -> String {
    sessions
        .iter()
        .map(|session| {
            let mut row = format!(
                "{}\t{}\t{}\t{}\t{}\t{}",
                session.id,
                session.code.as_deref().unwrap_or("-"),
                session.agent,
                stands(session).word(),
                session.last,
                session.dir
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
    use adroit_protocol::FileDiff;

    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn summary(id: &str, code: Option<&str>, name: Option<&str>) -> SessionSummary {
        SessionSummary {
            id: id.into(),
            agent: "codex".into(),
            dir: "/w".into(),
            name: name.map(Into::into),
            code: code.map(Into::into),
            running: true,
            last: 9,
            ..SessionSummary::default()
        }
    }

    #[test]
    fn each_session_is_listed_on_a_line_with_its_code_and_how_it_stands() {
        let session = |id, running, working, waiting, name| SessionSummary {
            running,
            working,
            waiting,
            ..summary(id, (id == "a").then_some("k7f3"), name)
        };
        assert_eq!(
            rows(&[
                session("a", true, true, true, Some("api")),
                session("b", true, true, false, None),
                session("c", true, false, false, None),
                session("d", false, false, false, None),
            ]),
            "a\tk7f3\tcodex\twaiting\t9\t/w\tapi\nb\t-\tcodex\tworking\t9\t/w\nc\t-\tcodex\tidle\t9\t/w\nd\t-\tcodex\tstopped\t9\t/w"
        );
    }

    #[test]
    fn a_session_is_found_by_its_id_its_code_or_a_name_no_other_has() {
        let sessions = [
            summary("s1", Some("k7f3"), Some("api")),
            summary("s2", Some("s1x"), Some("web")),
            summary("s3", None, Some("web")),
        ];
        let id = |word| found(&sessions, word).map(|session| session.id.as_str());
        assert_eq!(id("s2"), Ok("s2"));
        assert_eq!(id("k7f3"), Ok("s1"));
        assert_eq!(id("api"), Ok("s1"));
        assert_eq!(
            id("web"),
            Err("2 sessions are named web: name one by its id or its code".into())
        );
        assert_eq!(id("cli"), Err("no session is named cli".into()));
    }

    fn event(seq: u64, kind: EventKind) -> SessionReply {
        SessionReply::Event(SessionEvent { seq, at: 0, kind })
    }

    fn turn(seq: u64) -> SessionReply {
        event(
            seq,
            EventKind::TurnStarted {
                turn: format!("t{seq}"),
            },
        )
    }

    #[test]
    fn the_last_turns_are_told_from_where_the_earliest_of_them_started() {
        let log = [
            SessionReply::Truncated { first: 3 },
            turn(3),
            turn(4),
            turn(5),
        ];
        assert_eq!(last_turns(&log, 1), &log[3..]);
        assert_eq!(last_turns(&log, 2), &log[2..]);
        assert_eq!(last_turns(&log, 9), &log[..]);
        assert!(last_turns(&log, 0).is_empty());
    }

    #[test]
    fn the_files_a_session_changed_are_told_once_each() {
        let finished = |seq, paths: &[&str]| {
            event(
                seq,
                EventKind::ToolFinished {
                    tool: "edit".into(),
                    output: String::new(),
                    failed: false,
                    diffs: paths
                        .iter()
                        .map(|path| FileDiff {
                            path: path.to_string(),
                            patch: String::new(),
                            created: false,
                            deleted: false,
                        })
                        .collect(),
                },
            )
        };
        let log = [
            finished(1, &["src/a.rs", "src/b.rs"]),
            turn(2),
            finished(3, &["src/a.rs", "README.md"]),
        ];
        assert_eq!(changed(&log), ["src/a.rs", "src/b.rs", "README.md"]);
    }

    #[test]
    fn a_wait_settles_once_a_turn_ends_or_the_agent_asks() {
        let ended = EventKind::TurnInterrupted { turn: "t".into() };
        assert_eq!(settles(&ended), Some(Stands::Idle));
        let asked = EventKind::Asked {
            ask: "a1".into(),
            question: Question::Input {
                prompt: "Which?".into(),
            },
        };
        assert_eq!(settles(&asked), Some(Stands::Waiting));
        assert_eq!(settles(&EventKind::TurnStarted { turn: "t".into() }), None);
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
