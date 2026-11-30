//! `adroit session …`: the sessions the environment's server drives through
//! their agents' own protocols — started, listed, shown, prompted, waited
//! for, watched, answered, interrupted, ended, resumed and opened in the
//! agent's own TUI. A start asked from inside a session goes to that
//! session's delegation socket instead, which opens the new one beside it.

use std::path::PathBuf;
use std::time::Duration;

use adroit_model::links::TURNS;
use adroit_model::{AgentPermissions, CustomPermissions};
use adroit_protocol::{Delivery, Reply};

use crate::delegation::Started;

pub mod command;
pub mod driven;

pub const USAGE: &str = "usage: adroit [--env <name>] session start [--agent claude|codex|pi|opencode] [--dir <path> | --scratch] [--model <model>] [--profile <id>] [--permissions <default|read_only> | --permissions-file <path> | --permission-mode <mode>] [--name <name>] [--id <uuid>] [--json] [-- <prompt>]
       adroit session start … [--worktree [--base <rev>]] [--background]   (from inside a session, without --scratch, --permission-mode or --id)
       adroit [--env <name>] session list [--dir <path>] [--ended] [--json]
       adroit [--env <name>] session show <session> [--turns <n>] [--json]
       adroit [--env <name>] session send <session> [--steer|--follow-up] [--image <file>…] [-- <prompt>]
       adroit [--env <name>] session wait <session> [--timeout <secs>] [--json]
       adroit [--env <name>] session watch [--once]
       adroit [--env <name>] session events <session> [--from <seq>] [--follow] [--json]
       adroit [--env <name>] session answer <session> <ask> allow [--always] | deny [--reason <text>] | choose <n>… | text [<text>…]
       adroit [--env <name>] session interrupt|end <session>
       adroit [--env <name>] session rename <session> <name>
       adroit [--env <name>] session forget <session>
       adroit [--env <name>] session resume <session> [-- <prompt>]
       adroit [--env <name>] session tui|changes <session> [--json]
A session is named by its id, its code, or a name no other session has.";

/// How long a wait waits unless told.
const WAIT: Duration = Duration::from_secs(60);
const WAIT_MOST: u64 = 24 * 60 * 60;

/// What `adroit session start` was asked for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Start {
    dir: Option<PathBuf>,
    worktree: bool,
    base: Option<String>,
    name: Option<String>,
    permissions: Option<AgentPermissions>,
    permissions_file: Option<PathBuf>,
    agent: Option<adroit_model::Agent>,
    profile: Option<adroit_model::profile::ProfileId>,
    model: Option<String>,
    /// The agent's own permission mode, in its own words.
    permission_mode: Option<String>,
    /// The id the new session goes by, when the caller picks it: a v4 UUID.
    id: Option<String>,
    /// Runs in a folder of its own under the server's scratch folder.
    scratch: bool,
    /// Only listed, never opened in a window.
    background: bool,
    /// What was started is printed as JSON rather than its name alone.
    json: bool,
    /// `None` when the prompt is to be read from standard input.
    prompt: Option<String>,
}

fn parse_start(args: &[String]) -> Option<Start> {
    let mut asked = Start::default();
    let mut rest = args.iter();
    let mut permissions_given = false;
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--dir" => asked.dir = Some(rest.next()?.into()),
            "--worktree" => asked.worktree = true,
            "--base" => asked.base = Some(rest.next()?.clone()),
            "--name" => asked.name = Some(rest.next()?.clone()),
            "--background" => asked.background = true,
            "--json" => asked.json = true,
            "--permissions" if !permissions_given => {
                asked.permissions = Some(match rest.next()?.as_str() {
                    "default" => AgentPermissions::Default,
                    "read_only" => AgentPermissions::ReadOnly,
                    _ => return None,
                });
                permissions_given = true;
            }
            "--permissions-file" if !permissions_given => {
                asked.permissions_file = Some(rest.next()?.into());
                permissions_given = true;
            }
            "--agent" => asked.agent = Some(adroit_model::Agent::parse(rest.next()?)?),
            "--profile" => asked.profile = Some(rest.next()?.parse().ok()?),
            "--model" => {
                let model = rest.next()?.trim();
                if model.is_empty() {
                    return None;
                }
                asked.model = Some(model.into());
            }
            "--permission-mode" => asked.permission_mode = Some(rest.next()?.clone()),
            "--id" => {
                let id = rest.next()?;
                asked.id = Some(driven::is_new_session(id).then(|| id.clone())?);
            }
            "--scratch" => asked.scratch = true,
            "--" => {
                let words: Vec<&str> = rest.by_ref().map(String::as_str).collect();
                asked.prompt = Some(words.join(" "));
            }
            _ => return None,
        }
    }
    (asked.worktree || asked.base.is_none()).then_some(asked)
}

impl Start {
    /// An option given that a start asked from inside a session, or from
    /// outside one, does not take; and why.
    fn misplaced(&self, inside: bool) -> Option<String> {
        let given = match inside {
            false => vec![
                ("--worktree", self.worktree),
                ("--background", self.background),
            ],
            true => vec![
                ("--permission-mode", self.permission_mode.is_some()),
                ("--id", self.id.is_some()),
                ("--scratch", self.scratch),
            ],
        };
        let (flag, _) = given.into_iter().find(|(_, given)| *given)?;
        Some(match inside {
            false => format!("{flag} is taken only by a start one session asks for another"),
            true => format!("{flag} is taken only by a start asked outside a session"),
        })
    }
}

/// What `adroit session <args>` asks.
#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Start(Start),
    List {
        dir: Option<String>,
        /// Whether sessions whose driver ended are listed too.
        ended: bool,
        json: bool,
    },
    /// How the session stands, and what its last `turns` turns said.
    Show {
        session: String,
        turns: usize,
        json: bool,
    },
    /// A prompt; read from standard input when none is given.
    Send {
        session: String,
        text: Option<String>,
        delivery: Option<Delivery>,
        /// Image files that go with it, in their order.
        images: Vec<PathBuf>,
    },
    Wait {
        session: String,
        timeout: Duration,
        json: bool,
    },
    /// Each session as it is listed, then as it changes; with `once`, only
    /// as listed.
    Watch {
        once: bool,
    },
    /// What the log holds from `from` on; with `follow`, then each event as
    /// it happens.
    Events {
        session: String,
        from: u64,
        follow: bool,
        json: bool,
    },
    /// An answer; a text one is read from standard input when none is given.
    Answer {
        session: String,
        ask: String,
        reply: Option<Reply>,
    },
    Interrupt {
        session: String,
    },
    End {
        session: String,
    },
    Rename {
        session: String,
        name: String,
    },
    /// The session let go of once its driver ended: listed no longer, and its
    /// log gone.
    Forget {
        session: String,
    },
    /// Its agent started again on its conversation, and prompted when a
    /// prompt is given.
    Resume {
        session: String,
        text: Option<String>,
    },
    Tui {
        session: String,
        json: bool,
    },
    /// The files its tools changed.
    Changes {
        session: String,
        json: bool,
    },
    /// A command of sessions shown on a screen, which driven sessions do
    /// without; and what to do instead.
    Gone(&'static str),
}

impl Asked {
    /// Why a session may not ask this of another, if it may not.
    fn refused_to_a_session(&self) -> Option<&'static str> {
        match self {
            Asked::Send { .. } | Asked::Resume { text: Some(_), .. } => Some(
                "a session asks another for work with the `request` tool, and tells it what it should know with the `send` tool",
            ),
            Asked::Answer { .. }
            | Asked::Interrupt { .. }
            | Asked::End { .. }
            | Asked::Rename { .. }
            | Asked::Forget { .. } => {
                Some("a session cannot answer, interrupt, end, rename or forget another")
            }
            _ => None,
        }
    }
}

/// The options given after a command, each once: those that take a value
/// with it, the others alone.
struct Options<'a> {
    given: Vec<(&'a str, Option<&'a str>)>,
}

impl<'a> Options<'a> {
    fn of(mut rest: &[&'a str], valued: &[&str], alone: &[&str]) -> Result<Self, String> {
        let mut given: Vec<(&'a str, Option<&'a str>)> = Vec::new();
        loop {
            let (flag, value, more) = match rest {
                [] => break,
                [flag, value, more @ ..] if valued.contains(flag) => (*flag, Some(*value), more),
                [flag, more @ ..] if alone.contains(flag) => (*flag, None, more),
                _ => return Err(USAGE.into()),
            };
            if given.iter().any(|(seen, _)| *seen == flag) {
                return Err(format!("{flag} is given once"));
            }
            given.push((flag, value));
            rest = more;
        }
        Ok(Self { given })
    }

    fn has(&self, flag: &str) -> bool {
        self.given.iter().any(|(seen, _)| *seen == flag)
    }

    fn value(&self, flag: &str) -> Option<&'a str> {
        self.given
            .iter()
            .find(|(seen, _)| *seen == flag)
            .and_then(|(_, value)| *value)
    }
}

/// What `args`, the words after `adroit session`, ask; why not, when they
/// ask nothing it does.
pub fn parse(args: &[String]) -> Result<Asked, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let session = |word: &str| match word.starts_with('-') {
        true => Err(USAGE.to_string()),
        false => Ok(word.to_string()),
    };
    let asked = match words.as_slice() {
        ["start", ..] => Asked::Start(parse_start(&args[1..]).ok_or(USAGE)?),
        ["open", ..] => Asked::Gone(
            "`session open` is gone: a session is driven through its agent's protocol, not shown on a screen; `adroit session tui <session>` prints the command that opens it in its agent's own TUI",
        ),
        ["explain", ..] => Asked::Gone(
            "`session explain` is gone: it judged a session by its screen; `adroit session events <session>` tells what it does",
        ),
        ["profiles", ..] => Asked::Gone(
            "`session profiles` is gone: `adroit session start` names the agent with --agent and its model with --model",
        ),
        ["list", rest @ ..] => {
            let options = Options::of(rest, &["--dir"], &["--ended", "--json"])?;
            Asked::List {
                dir: options.value("--dir").map(Into::into),
                ended: options.has("--ended"),
                json: options.has("--json"),
            }
        }
        ["show", id, rest @ ..] => {
            let options = Options::of(rest, &["--turns"], &["--json"])?;
            let turns = match options.value("--turns") {
                None => 1,
                Some(turns) => turns
                    .parse()
                    .ok()
                    .filter(|turns| (1..=TURNS).contains(turns))
                    .ok_or(format!("--turns takes a number from 1 to {TURNS}"))?,
            };
            Asked::Show {
                session: session(id)?,
                turns,
                json: options.has("--json"),
            }
        }
        ["send", id, rest @ ..] => {
            let (delivery, mut rest) = match rest {
                ["--steer", rest @ ..] => (Some(Delivery::Steer), rest),
                ["--follow-up", rest @ ..] => (Some(Delivery::FollowUp), rest),
                rest => (None, rest),
            };
            let mut images = Vec::new();
            while let ["--image", path, more @ ..] = rest {
                images.push(PathBuf::from(path));
                rest = more;
            }
            Asked::Send {
                session: session(id)?,
                text: prompt(rest)?,
                delivery,
                images,
            }
        }
        ["wait", id, rest @ ..] => {
            let options = Options::of(rest, &["--timeout"], &["--json"])?;
            let timeout = match options.value("--timeout") {
                None => WAIT,
                Some(secs) => secs
                    .parse()
                    .ok()
                    .filter(|secs| (1..=WAIT_MOST).contains(secs))
                    .map(Duration::from_secs)
                    .ok_or(format!("--timeout takes seconds, from 1 to {WAIT_MOST}"))?,
            };
            Asked::Wait {
                session: session(id)?,
                timeout,
                json: options.has("--json"),
            }
        }
        ["watch"] => Asked::Watch { once: false },
        ["watch", "--once"] => Asked::Watch { once: true },
        ["events", id, rest @ ..] => {
            let options = Options::of(rest, &["--from"], &["--follow", "--json"])?;
            let from = match options.value("--from") {
                None => 1,
                Some(seq) => seq
                    .parse()
                    .ok()
                    .filter(|seq| *seq >= 1)
                    .ok_or("--from takes the number of an event, from 1")?,
            };
            Asked::Events {
                session: session(id)?,
                from,
                follow: options.has("--follow"),
                json: options.has("--json"),
            }
        }
        ["answer", id, ask, reply @ ..] => Asked::Answer {
            session: session(id)?,
            ask: ask.to_string(),
            reply: reply_of(reply)?,
        },
        ["interrupt", id] => Asked::Interrupt {
            session: session(id)?,
        },
        ["end", id] => Asked::End {
            session: session(id)?,
        },
        ["rename", id, name] if !name.trim().is_empty() => Asked::Rename {
            session: session(id)?,
            name: name.to_string(),
        },
        ["forget", id] => Asked::Forget {
            session: session(id)?,
        },
        ["resume", id] => Asked::Resume {
            session: session(id)?,
            text: None,
        },
        ["resume", id, text @ ..] => Asked::Resume {
            session: session(id)?,
            text: Some(prompt(text)?.ok_or(USAGE)?),
        },
        ["tui", id, rest @ ..] => Asked::Tui {
            session: session(id)?,
            json: Options::of(rest, &[], &["--json"])?.has("--json"),
        },
        ["changes", id, rest @ ..] => Asked::Changes {
            session: session(id)?,
            json: Options::of(rest, &[], &["--json"])?.has("--json"),
        },
        _ => return Err(USAGE.into()),
    };
    Ok(asked)
}

/// The prompt given after a double dash; none when nothing is given, to be
/// read from standard input.
fn prompt(words: &[&str]) -> Result<Option<String>, String> {
    match words {
        [] => Ok(None),
        ["--", words @ ..] if !words.is_empty() => Ok(Some(words.join(" "))),
        _ => Err(USAGE.into()),
    }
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

/// What a start that gave `started` prints, as `json` asks.
fn printed(started: &Started, json: bool) -> String {
    match json {
        true => serde_json::to_string(started).expect("a started session is serializable"),
        false => started.name.clone(),
    }
}

/// Why `adroit session start` did not start a session.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// What it was asked cannot be done as asked.
    Asked(String),
    /// Starting it failed.
    Run(String),
}

/// A start asked for, its prompt and the folder it starts in settled.
#[derive(Debug)]
struct Prepared {
    asked: Start,
    dir: PathBuf,
    prompt: String,
}

/// What `asked` lets its agent do: the custom permissions in the file it
/// names, read in `cwd`, or those it names.
fn permissions(asked: &Start, cwd: &std::path::Path) -> Result<Option<AgentPermissions>, Failure> {
    let Some(path) = &asked.permissions_file else {
        return Ok(asked.permissions.clone());
    };
    let permissions = std::fs::read_to_string(cwd.join(path))
        .map_err(|e| e.to_string())
        .and_then(|text| {
            serde_json::from_str::<CustomPermissions>(&text).map_err(|e| e.to_string())
        })
        .map_err(|e| Failure::Asked(format!("cannot read custom permissions: {e}")))?;
    Ok(Some(AgentPermissions::Custom(Box::new(permissions))))
}

/// `asked`, as run in `cwd` with `input` on its standard input: its custom
/// permissions read, its prompt taken and the folder it starts in found.
fn prepared(
    mut asked: Start,
    input: Option<String>,
    cwd: &std::path::Path,
) -> Result<Prepared, Failure> {
    asked.permissions = permissions(&asked, cwd)?;
    let prompt = asked
        .prompt
        .clone()
        .or(input)
        .unwrap_or_default()
        .trim()
        .to_string();
    if prompt.is_empty() {
        return Err(Failure::Asked("the prompt is empty".into()));
    }
    let dir = asked
        .dir
        .as_ref()
        .map_or_else(|| cwd.to_path_buf(), |d| cwd.join(d));
    let dir =
        std::fs::canonicalize(&dir).map_err(|e| Failure::Run(format!("{}: {e}", dir.display())))?;
    Ok(Prepared { asked, dir, prompt })
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn the_prompt_follows_the_options_after_a_double_dash() {
        assert_eq!(
            parse_start(&args(&[
                "--dir",
                "/src/api",
                "--name",
                "flaky",
                "--permissions",
                "read_only",
                "--",
                "find why",
                "--it fails"
            ])),
            Some(Start {
                dir: Some("/src/api".into()),
                name: Some("flaky".into()),
                permissions: Some(AgentPermissions::ReadOnly),
                prompt: Some("find why --it fails".into()),
                ..Start::default()
            })
        );
    }

    #[test]
    fn the_command_can_choose_an_agent_and_rejects_an_unknown_one() {
        let agent = |words: &[&str]| parse_start(&args(words)).map(|asked| asked.agent);
        assert_eq!(
            agent(&["--agent", "codex", "--", "hello"]),
            Some(Some(adroit_model::Agent::Codex))
        );
        assert_eq!(
            agent(&["--agent", "claude"]),
            Some(Some(adroit_model::Agent::Claude))
        );
        assert_eq!(
            agent(&["--agent", "pi"]),
            Some(Some(adroit_model::Agent::Pi))
        );
        assert_eq!(agent(&["--agent", "other"]), None);
        assert_eq!(agent(&["--agent"]), None);
        assert_eq!(agent(&["--", "--agent codex"]), Some(None));
    }

    #[test]
    fn the_command_can_name_a_profile_by_its_id() {
        let asked = parse_start(&args(&["--profile", "claude-work", "--", "go"])).unwrap();
        assert_eq!(
            asked.profile.map(String::from).as_deref(),
            Some("claude-work")
        );
        assert_eq!(parse_start(&args(&["--profile", "Claude Work"])), None);
        assert_eq!(parse_start(&args(&["--profile"])), None);
    }

    #[test]
    fn a_session_started_is_printed_by_its_name_or_whole_as_json() {
        let started = Started {
            id: adroit_model::SessionId::new(),
            code: "k7f3".parse().unwrap(),
            name: "fix".into(),
            dir: "/repo".into(),
        };
        assert_eq!(printed(&started, false), "fix");
        let told: Value = serde_json::from_str(&printed(&started, true)).unwrap();
        assert_eq!(
            told,
            serde_json::json!({"id": started.id, "code": "k7f3", "name": "fix", "dir": "/repo"})
        );
        assert!(parse_start(&args(&["--json", "--", "go"])).unwrap().json);
    }

    #[test]
    fn a_base_revision_is_taken_only_for_a_new_worktree() {
        let asked = parse_start(&args(&["--worktree", "--base", "main", "--", "go"])).unwrap();
        assert!(asked.worktree);
        assert_eq!(asked.base.as_deref(), Some("main"));
        assert_eq!(parse_start(&args(&["--base", "main", "--", "go"])), None);
    }

    #[test]
    fn a_session_opens_in_the_window_unless_started_in_the_background() {
        assert!(!parse_start(&args(&["--", "go"])).unwrap().background);
        assert!(
            parse_start(&args(&["--background", "--", "go"]))
                .unwrap()
                .background
        );
    }

    #[test]
    fn without_a_double_dash_the_prompt_is_left_to_standard_input() {
        assert_eq!(parse_start(&args(&[])), Some(Start::default()));
    }

    #[test]
    fn permissions_are_explicit_and_the_removed_reader_flag_is_not_an_alias() {
        assert_eq!(parse_start(&args(&["--read-only"])), None);
        assert_eq!(parse_start(&args(&["--permissions", "unknown"])), None);
        assert_eq!(
            parse_start(&args(&[
                "--permissions",
                "read_only",
                "--permissions-file",
                "/profile.json"
            ])),
            None
        );
        let asked = parse_start(&args(&[
            "--permissions-file",
            "/profile.json",
            "--",
            "review",
        ]))
        .unwrap();
        assert_eq!(asked.permissions_file, Some("/profile.json".into()));
    }

    #[test]
    fn a_model_is_specific_to_the_requested_launch_and_not_part_of_the_prompt() {
        let asked = parse_start(&args(&[
            "--agent", "codex", "--model", "my model", "--", "review",
        ]))
        .unwrap();
        assert_eq!(asked.model.as_deref(), Some("my model"));
        assert_eq!(asked.prompt.as_deref(), Some("review"));
        assert_eq!(parse_start(&args(&["--model"])), None);
        assert_eq!(parse_start(&args(&["--model", " "])), None);
        assert!(
            parse_start(&args(&["--", "--model", "haiku"]))
                .unwrap()
                .model
                .is_none()
        );
    }

    #[test]
    fn an_unknown_option_or_one_missing_its_value_is_refused() {
        assert_eq!(parse_start(&args(&["--unknown", "x"])), None);
        assert_eq!(parse_start(&args(&["find why"])), None);
        assert_eq!(parse_start(&args(&["--dir"])), None);
    }

    #[test]
    fn a_start_asked_as_a_session_reads_its_permissions_and_prompt_where_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("p.json"),
            r#"{"agent":"claude","permission_mode":"plan","disallowed_tools":[]}"#,
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let asked = parse_start(&args(&["--permissions-file", "p.json", "--dir", "sub"])).unwrap();
        let prepared = prepared(asked, Some("  go on \n".into()), dir.path()).unwrap();
        assert_eq!(prepared.prompt, "go on");
        assert_eq!(
            prepared.dir,
            std::fs::canonicalize(dir.path().join("sub")).unwrap()
        );
        assert!(matches!(
            prepared.asked.permissions,
            Some(AgentPermissions::Custom(_))
        ));

        let empty = prepared_err(
            parse_start(&args(&[])).unwrap(),
            Some(" ".into()),
            dir.path(),
        );
        assert_eq!(empty, Failure::Asked("the prompt is empty".into()));
        let unread = prepared_err(
            parse_start(&args(&["--permissions-file", "missing.json", "--", "go"])).unwrap(),
            None,
            dir.path(),
        );
        assert!(matches!(unread, Failure::Asked(_)), "{unread:?}");
    }

    fn prepared_err(asked: Start, input: Option<String>, cwd: &std::path::Path) -> Failure {
        prepared(asked, input, cwd).unwrap_err()
    }

    #[test]
    fn a_start_from_outside_a_session_takes_what_a_driven_session_is_started_with() {
        let start = parse_start(&args(&[
            "--agent",
            "claude",
            "--permission-mode",
            "acceptEdits",
            "--id",
            "0b6f9b2e-6c1a-4d7e-9f3a-2c8d5e1b7a40",
            "--scratch",
            "--profile",
            "claude-work",
            "--permissions",
            "read_only",
            "--",
            "go",
        ]))
        .unwrap();
        assert_eq!(start.permission_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(
            start.id.as_deref(),
            Some("0b6f9b2e-6c1a-4d7e-9f3a-2c8d5e1b7a40")
        );
        assert!(start.scratch);
        assert_eq!(start.misplaced(false), None);
        assert_eq!(
            start.misplaced(true),
            Some("--permission-mode is taken only by a start asked outside a session".into())
        );
        let worktree = parse_start(&args(&["--worktree", "--", "go"])).unwrap();
        assert_eq!(worktree.misplaced(true), None);
        assert_eq!(
            worktree.misplaced(false),
            Some("--worktree is taken only by a start one session asks for another".into())
        );
        let background = parse_start(&args(&["--background", "--", "go"])).unwrap();
        assert_eq!(
            background.misplaced(false),
            Some("--background is taken only by a start one session asks for another".into())
        );
        let scratch = parse_start(&args(&["--scratch", "--", "go"])).unwrap();
        assert_eq!(
            scratch.misplaced(true),
            Some("--scratch is taken only by a start asked outside a session".into())
        );
        for id in [
            "a/b",
            "s9",
            "0b6f9b2e-6c1a-1d7e-9f3a-2c8d5e1b7a40",
            "0B6F9B2E-6C1A-4D7E-9F3A-2C8D5E1B7A40",
        ] {
            assert_eq!(parse_start(&args(&["--id", id])), None, "{id}");
        }
    }

    fn asked(words: &[&str]) -> Result<Asked, String> {
        parse(&args(words))
    }

    #[test]
    fn each_command_takes_its_own_options_once_and_no_other() {
        assert_eq!(
            asked(&["list", "--json", "--dir", "/src", "--ended"]),
            Ok(Asked::List {
                dir: Some("/src".into()),
                ended: true,
                json: true,
            })
        );
        assert_eq!(
            asked(&["show", "api", "--turns", "3"]),
            Ok(Asked::Show {
                session: "api".into(),
                turns: 3,
                json: false,
            })
        );
        assert_eq!(
            asked(&["wait", "api", "--json"]),
            Ok(Asked::Wait {
                session: "api".into(),
                timeout: WAIT,
                json: true,
            })
        );
        assert_eq!(
            asked(&["events", "s", "--from", "40", "--follow"]),
            Ok(Asked::Events {
                session: "s".into(),
                from: 40,
                follow: true,
                json: false,
            })
        );
        assert_eq!(
            asked(&["rename", "s", "the api"]),
            Ok(Asked::Rename {
                session: "s".into(),
                name: "the api".into(),
            })
        );
        assert_eq!(
            asked(&["forget", "s"]),
            Ok(Asked::Forget {
                session: "s".into()
            })
        );
        assert_eq!(
            asked(&["list", "--json", "--json"]),
            Err("--json is given once".into())
        );
        for wrong in [
            &["list", "--turns", "2"][..],
            &["show"],
            &["show", "--json"],
            &["show", "api", "--turns", "0"],
            &["wait", "api", "--timeout", "0"],
            &["watch", "--since", "3"],
            &["events", "s", "--from", "0"],
            &["interrupt", "a", "b"],
            &["rename", "s"],
            &["rename", "s", ""],
            &["forget", "s", "x"],
            &["tui", "s", "--follow"],
            &["window"],
        ] {
            assert!(asked(wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_prompt_is_given_after_a_double_dash_or_read_from_standard_input() {
        assert_eq!(
            asked(&["send", "s", "--steer", "--", "and", "the", "docs"]),
            Ok(Asked::Send {
                session: "s".into(),
                text: Some("and the docs".into()),
                delivery: Some(Delivery::Steer),
                images: Vec::new(),
            })
        );
        assert_eq!(
            asked(&["send", "s"]),
            Ok(Asked::Send {
                session: "s".into(),
                text: None,
                delivery: None,
                images: Vec::new(),
            })
        );
        assert_eq!(
            asked(&[
                "send",
                "s",
                "--follow-up",
                "--image",
                "a.png",
                "--image",
                "b.png"
            ]),
            Ok(Asked::Send {
                session: "s".into(),
                text: None,
                delivery: Some(Delivery::FollowUp),
                images: vec!["a.png".into(), "b.png".into()],
            })
        );
        assert!(asked(&["send", "s", "--image"]).is_err());
        assert!(asked(&["send", "s", "loose"]).is_err());
        assert!(asked(&["send", "s", "--"]).is_err());
        assert_eq!(
            asked(&["resume", "s", "--", "go", "on"]),
            Ok(Asked::Resume {
                session: "s".into(),
                text: Some("go on".into()),
            })
        );
        assert_eq!(
            asked(&["resume", "s"]),
            Ok(Asked::Resume {
                session: "s".into(),
                text: None,
            })
        );
        assert!(asked(&["resume", "s", "--"]).is_err());
    }

    #[test]
    fn an_answer_is_written_as_the_reply_it_gives() {
        let answer = |words: &[&str]| match asked(words) {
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
    fn what_only_a_session_on_a_screen_could_do_is_refused_with_what_to_do_instead() {
        for gone in ["open", "explain", "profiles"] {
            let Ok(Asked::Gone(why)) = asked(&[gone, "api"]) else {
                panic!("{gone} is not refused");
            };
            assert!(why.contains("adroit session"), "{why}");
        }
    }

    #[test]
    fn a_session_may_look_at_another_but_not_steer_it() {
        let refused = |words: &[&str]| asked(words).unwrap().refused_to_a_session().is_some();
        assert!(refused(&["send", "s", "--", "go"]));
        assert!(refused(&["answer", "s", "a1", "allow"]));
        assert!(refused(&["end", "s"]));
        assert!(refused(&["rename", "s", "api"]));
        assert!(refused(&["forget", "s"]));
        assert!(refused(&["resume", "s", "--", "go"]));
        assert!(!refused(&["resume", "s"]));
        assert!(!refused(&["wait", "s"]));
        assert!(!refused(&["list"]));
    }
}
