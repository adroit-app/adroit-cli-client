//! The work host's conversation, on a link's `control` stream: a command is
//! run there as `adroit <args>`, and a change is asked by an ID, so that one
//! whose answer was lost is never made twice.

use std::path::PathBuf;
use std::time::Duration;

use adroit_link::Connection as Link;
use adroit_protocol::conversation::Connection;
use adroit_protocol::{Answer, Ask, Event, MutationStamp, MutationState, Request, SPOKEN, agree};

/// The exit status of a command whose answer was lost after it was asked:
/// it may have been carried out, so it is to be checked rather than asked
/// again.
pub const OUTCOME_UNKNOWN: i32 = 6;

/// How long a command is given beyond the time it says it waits.
const ANSWERS_IN: Duration = Duration::from_secs(30);

/// How long to wait before asking again what came of a change still being
/// carried out.
const STILL_CARRIED_OUT: Duration = Duration::from_secs(1);

/// What a command the work host ran wrote, and its exit status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// Why a command came to no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unanswered {
    /// It was not carried out, or failed.
    Failed(String),
    /// Its answer was lost once it was asked: it may have been carried out.
    Unknown(String),
}

impl Unanswered {
    pub fn code(&self) -> i32 {
        match self {
            Self::Failed(_) => 1,
            Self::Unknown(_) => OUTCOME_UNKNOWN,
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Failed(text) | Self::Unknown(text) => text,
        }
    }
}

/// `adroit <args>` as the work host behind `link` ran it in `cwd`, with
/// `input` on its standard input, given `waits` beyond its usual time. A
/// `scoped` command runs in the work environment `$ADROIT_ENVIRONMENT`
/// names, as one typed in a session of that environment does.
pub async fn ran(
    link: &Link,
    args: Vec<String>,
    cwd: PathBuf,
    input: Option<String>,
    waits: Option<Duration>,
    scoped: bool,
) -> Result<Ran, Unanswered> {
    let ask = Ask::Run { args, cwd, input };
    let changes = ask.mutates();
    let answered = tokio::time::timeout(ANSWERS_IN + waits.unwrap_or_default(), asked(link, ask, scoped))
        .await
        .unwrap_or_else(|_| {
            Err(match changes {
                true => Unanswered::Unknown(
                    "the server did not answer in time; whether the command was carried out is unknown, and it was not asked again".into(),
                ),
                false => Unanswered::Failed("the server did not answer in time".into()),
            })
        })?;
    match answered {
        Answer::Ran {
            stdout,
            stderr,
            code,
        } => Ok(Ran {
            stdout,
            stderr,
            code,
        }),
        Answer::Failed { text } => Err(Unanswered::Failed(text)),
        Answer::Unconfirmed { text } => Err(Unanswered::Unknown(text)),
        answer => Err(Unanswered::Failed(format!(
            "the server answered {answer:?}"
        ))),
    }
}

async fn asked(link: &Link, ask: Ask, scoped: bool) -> Result<Answer, Unanswered> {
    let failed = |text: String| Unanswered::Failed(text);
    let control = link
        .open("control")
        .map_err(|e| failed(format!("cannot open the server's work: {e}")))?;
    let control = adroit_link::pipe(control);
    let opened = match scoped {
        true => Connection::open(control).await,
        false => Connection::open_unscoped(control).await,
    };
    let mut connection =
        opened.map_err(|e| failed(format!("cannot reach the server's work host: {e}")))?;
    if agree(SPOKEN, &connection.hello.speaks).is_none() {
        return Err(failed(
            "the server's work host speaks no version this adroit does".into(),
        ));
    }
    let gone = |e: std::io::Error| failed(format!("the connection to the server was lost: {e}"));
    connection
        .requests
        .send(&Request::Hello {
            versions: SPOKEN.to_vec(),
        })
        .await
        .map_err(gone)?;
    loop {
        match connection.events.next().await.map_err(gone)? {
            Some(Event::Welcome { .. }) => break,
            Some(Event::Refused { .. }) | None => {
                return Err(failed("the server's work host refused the protocol".into()));
            }
            _ => {}
        }
    }
    let stamp = stamp_of(&connection.hello)?;
    let reads = !ask.mutates();
    let mut asked_before = 0;
    if reads || stamp.is_none() {
        let answer = answer_to(&mut connection, 1, ask.clone())
            .await
            .map_err(|text| match reads {
                true => failed(format!("the connection to the server was lost: {text}")),
                false => Unanswered::Unknown(format!(
                    "the connection to the server was lost ({text}); whether the command was carried out is unknown, and it was not asked again"
                )),
            })?;
        if !taken_for_a_change(&answer) {
            return Ok(answer);
        }
        // Refused before it was carried out: asked again by an ID.
        asked_before = 1;
    }
    let stamp = match stamp {
        Some(stamp) => stamp,
        None => return Err(failed("the server's work host gave no change epoch".into())),
    };
    changed(&mut connection, asked_before, stamp, ask, reads).await
}

/// The ID a change asked of the work host that said `hello` goes under;
/// none when it says nothing a change could be kept by.
fn stamp_of(hello: &adroit_protocol::Hello) -> Result<Option<MutationStamp>, Unanswered> {
    let (Some(work), Some(terminal), Some(epoch)) =
        (&hello.endpoint, &hello.terminal, hello.mutation_epoch)
    else {
        return Ok(None);
    };
    Ok(Some(MutationStamp {
        instance: work.instance.clone(),
        work: work.generation.clone(),
        terminal: terminal.generation.clone(),
        epoch,
        id: random_id().map_err(Unanswered::Failed)?,
    }))
}

/// 16 random bytes in hexadecimal: an ID no one else picks.
pub fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "the system gave no random bytes".to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// What the work host answers `ask`, numbered `asked`.
async fn answer_to(connection: &mut Connection, asked: u64, ask: Ask) -> Result<Answer, String> {
    connection
        .requests
        .send(&Request::Ask {
            asked,
            ask: Box::new(ask),
        })
        .await
        .map_err(|e| e.to_string())?;
    loop {
        match connection.events.next().await {
            Ok(Some(Event::Answer {
                asked: answered,
                answer,
            })) if answered == asked => return Ok(answer),
            Ok(Some(_)) => {}
            Ok(None) => return Err("it closed".into()),
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Whether `answer` refuses what was asked as a change asked without an ID.
fn taken_for_a_change(answer: &Answer) -> bool {
    matches!(answer, Answer::Failed { text } if text == adroit_protocol::CHANGE_NEEDS_AN_ID)
}

/// What the work host answers `ask` asked under `stamp`, its outcome asked
/// after while it is carried out.
async fn changed(
    connection: &mut Connection,
    asked_before: u64,
    stamp: MutationStamp,
    ask: Ask,
    reads: bool,
) -> Result<Answer, Unanswered> {
    let lost = |why: String| match reads {
        true => Unanswered::Failed(format!("the connection to the server was lost: {why}")),
        false => Unanswered::Unknown(format!(
            "the connection to the server was lost ({why}); whether the command was carried out is unknown, and it was not asked again"
        )),
    };
    let mut asking = Ask::Apply {
        stamp: stamp.clone(),
        request: Box::new(Request::Ask {
            asked: 1,
            ask: Box::new(ask),
        }),
    };
    for asked in asked_before + 1.. {
        let status = match answer_to(connection, asked, asking).await.map_err(lost)? {
            Answer::Mutation { status } => status,
            Answer::Failed { text } => return Err(Unanswered::Failed(text)),
            answer => {
                return Err(Unanswered::Unknown(format!(
                    "the server answered {answer:?}; whether the command was carried out is unknown"
                )));
            }
        };
        match settled(status) {
            Settled::Answered(answer) => return Ok(answer),
            Settled::Unanswered(unanswered) => return Err(unanswered),
            Settled::Pending => {
                tokio::time::sleep(STILL_CARRIED_OUT).await;
                asking = Ask::MutationStatus {
                    stamp: stamp.clone(),
                };
            }
        }
    }
    unreachable!("a change is asked after until it is settled")
}

/// What a change the server was asked for came to, as far as it says.
#[derive(Debug, PartialEq)]
enum Settled {
    Answered(Answer),
    /// Still being carried out.
    Pending,
    Unanswered(Unanswered),
}

fn settled(status: MutationState) -> Settled {
    let unknown = |why: &str| {
        Settled::Unanswered(Unanswered::Unknown(format!(
            "{why}; whether the command was carried out is unknown, and it was not asked again"
        )))
    };
    match status {
        MutationState::Result { answer } => match *answer {
            Answer::Unconfirmed { text } => unknown(&text),
            answer => Settled::Answered(answer),
        },
        MutationState::Accepted => Settled::Pending,
        MutationState::Unknown => unknown("the server no longer knows what came of it"),
        MutationState::Retired => unknown("the server's hosts were replaced meanwhile"),
        MutationState::Conflict => Settled::Unanswered(Unanswered::Failed(
            "the server was asked another change by the same ID".into(),
        )),
        MutationState::Full => Settled::Unanswered(Unanswered::Failed(
            "the server holds too many changes; try again later".into(),
        )),
        MutationState::Rejected { text } => Settled::Unanswered(Unanswered::Failed(text)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ran_answer(stdout: &str) -> Answer {
        Answer::Ran {
            stdout: stdout.into(),
            stderr: String::new(),
            code: 0,
        }
    }

    #[test]
    fn a_change_still_carried_out_is_asked_after_and_any_other_outcome_settles_it() {
        assert_eq!(settled(MutationState::Accepted), Settled::Pending);
        assert_eq!(
            settled(MutationState::Result {
                answer: Box::new(ran_answer("done"))
            }),
            Settled::Answered(ran_answer("done"))
        );
        for unknown in [
            MutationState::Unknown,
            MutationState::Retired,
            MutationState::Result {
                answer: Box::new(Answer::Unconfirmed { text: "?".into() }),
            },
        ] {
            assert!(matches!(
                settled(unknown),
                Settled::Unanswered(Unanswered::Unknown(_))
            ));
        }
        for failed in [
            MutationState::Conflict,
            MutationState::Full,
            MutationState::Rejected { text: "no".into() },
        ] {
            assert!(matches!(
                settled(failed),
                Settled::Unanswered(Unanswered::Failed(_))
            ));
        }
    }
}
