//! `adroit session …`: start a session, list, show, message, wait for, watch
//! and steer the sessions of the environment's server. The server runs each
//! command; what is read here is what only this side has — the prompt or
//! the key on standard input, and the credential of a session it runs in.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use adroit_model::links::TURNS;
use adroit_model::{AgentPermissions, CustomPermissions, MessageId};
use serde::Deserialize;
use serde_json::Value;

use crate::cli::Target;
use crate::delegation::{self, Started};

pub const START_USAGE: &str = "usage: adroit session start [--dir <path>] [--worktree [--base <rev>]] [--name <name>] [--background] [--permissions <default|read_only> | --permissions-file <path>] [--agent <claude|codex|pi|opencode>] [--profile <id>] [--model <model>] [--json] [-- <prompt>]";

pub const EXPLAIN_USAGE: &str = "usage: adroit session explain <session> [--json]";

pub const USAGE: &str = "usage: adroit session list [--dir <path>] [--ended] [--json]\n       adroit session show <session> [--turns <n>] [--json]\n       adroit session send <session> --from <name> [--json] [-- <prompt>]\n       adroit session wait <session> [--timeout <secs>] [--json]\n       adroit session watch [--since <seq>] [--once]\n       adroit session answer <session> --question <id> (--allow | --deny [--reason <text>] | --reply <text>...) [--json] < key\n       adroit session interrupt|end <session> [--json] < key\n       adroit session resume <session> [--from <name> [-- <prompt>]] [--json]\n       adroit session open|changes <session> [--json]\n       adroit session profiles [--json]";

/// How long a wait waits unless told.
const WAIT: Duration = Duration::from_secs(60);
const WAIT_MOST: u64 = 24 * 60 * 60;
/// How long the server holds a watch's ask while nothing changes.
const PATIENCE: Duration = Duration::from_secs(25);
/// How long a watch waits before it asks a server that went away again.
const AGAIN: Duration = Duration::from_secs(1);

/// What `adroit session start` was asked for.
#[derive(Debug, Default, PartialEq, Eq)]
struct Start {
    dir: Option<PathBuf>,
    worktree: bool,
    base: Option<String>,
    name: Option<String>,
    permissions: AgentPermissions,
    permissions_file: Option<PathBuf>,
    agent: Option<adroit_model::Agent>,
    profile: Option<adroit_model::profile::ProfileId>,
    model: Option<String>,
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
                asked.permissions = match rest.next()?.as_str() {
                    "default" => AgentPermissions::Default,
                    "read_only" => AgentPermissions::ReadOnly,
                    _ => return None,
                };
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
            "--" => {
                let words: Vec<&str> = rest.by_ref().map(String::as_str).collect();
                asked.prompt = Some(words.join(" "));
            }
            _ => return None,
        }
    }
    (asked.worktree || asked.base.is_none()).then_some(asked)
}

/// How a session is steered: answered, interrupted or ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Given {
    Allow,
    Deny {
        reason: Option<String>,
    },
    /// One for each question asked at once, in their order.
    Replies(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Act {
    Answer { question: MessageId, given: Given },
    Interrupt,
    End,
}

/// What one of the commands on existing sessions asks.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    List {
        dir: Option<PathBuf>,
        ended: bool,
    },
    Show {
        session: String,
        turns: usize,
    },
    Send {
        session: String,
        from: String,
        /// None when it is to be read from standard input.
        prompt: Option<String>,
    },
    Wait {
        session: String,
        timeout: Duration,
    },
    Watch {
        since: Option<i64>,
        once: bool,
    },
    Steer {
        session: String,
        act: Act,
    },
    Resume {
        session: String,
        /// Who asks it for work as it is resumed.
        from: Option<String>,
        /// None when it is to be read from standard input.
        prompt: Option<String>,
    },
    Open {
        session: String,
    },
    Changes {
        session: String,
    },
    Profiles,
}

/// What `adroit session <args>` asks of existing sessions, and whether as
/// JSON; none when `args` do not say it.
fn parse(args: &[String]) -> Option<(Asked, bool)> {
    let (operation, rest) = args.split_first()?;
    let (mut session, mut dir, mut turns, mut from) = (None, None, None, None);
    let (mut timeout, mut prompt) = (None, None);
    let (mut since, mut once) = (None, false);
    let (mut question, mut given, mut reason) = (None, None, None);
    let mut replies = Vec::new();
    let (mut ended, mut json) = (false, false);
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        match (operation.as_str(), arg.as_str()) {
            (_, "--json") => json = true,
            ("list", "--dir") if dir.is_none() => dir = Some(PathBuf::from(rest.next()?)),
            ("list", "--ended") => ended = true,
            ("show", "--turns") if turns.is_none() => {
                turns = Some(rest.next()?.parse().ok().filter(|n| *n <= TURNS)?);
            }
            ("send" | "resume", "--from") if from.is_none() => from = Some(rest.next()?.clone()),
            ("send" | "resume", "--") => {
                let words: Vec<&str> = rest.by_ref().map(String::as_str).collect();
                prompt = Some(words.join(" "));
            }
            ("wait", "--timeout") if timeout.is_none() => {
                let secs = rest.next()?.parse().ok();
                timeout = Some(secs.filter(|s| (1..=WAIT_MOST).contains(s))?);
            }
            ("watch", "--since") if since.is_none() => {
                since = Some(rest.next()?.parse().ok().filter(|n| *n >= 0)?);
            }
            ("watch", "--once") => once = true,
            ("answer", "--question") if question.is_none() => {
                question = Some(rest.next()?.parse().ok()?);
            }
            ("answer", "--allow") if given.is_none() => given = Some(Given::Allow),
            ("answer", "--deny") if given.is_none() => {
                given = Some(Given::Deny { reason: None });
            }
            ("answer", "--reason") if reason.is_none() => reason = Some(rest.next()?.clone()),
            ("answer", "--reply") => replies.push(rest.next()?.clone()),
            (
                "show" | "send" | "wait" | "answer" | "interrupt" | "end" | "resume" | "open"
                | "changes",
                word,
            ) if !word.starts_with('-') && session.is_none() => {
                session = Some(word.to_string());
            }
            _ => return None,
        }
    }
    let asked = match operation.as_str() {
        "list" => Asked::List { dir, ended },
        "show" => Asked::Show {
            session: session?,
            turns: turns.unwrap_or(1),
        },
        "send" => Asked::Send {
            session: session?,
            from: from?,
            prompt,
        },
        "wait" => Asked::Wait {
            session: session?,
            timeout: timeout.map_or(WAIT, Duration::from_secs),
        },
        "watch" => Asked::Watch { since, once },
        "answer" => Asked::Steer {
            session: session?,
            act: Act::Answer {
                question: question?,
                given: answered(given, reason, replies)?,
            },
        },
        "resume" if from.is_some() || prompt.is_none() => Asked::Resume {
            session: session?,
            from,
            prompt,
        },
        "open" => Asked::Open { session: session? },
        "changes" => Asked::Changes { session: session? },
        "profiles" => Asked::Profiles,
        "interrupt" => Asked::Steer {
            session: session?,
            act: Act::Interrupt,
        },
        "end" => Asked::Steer {
            session: session?,
            act: Act::End,
        },
        _ => return None,
    };
    Some((asked, json))
}

/// The one answer the options give; none when they give none or several.
fn answered(given: Option<Given>, reason: Option<String>, replies: Vec<String>) -> Option<Given> {
    match (given, reason, replies.is_empty()) {
        (Some(Given::Deny { .. }), reason, true) => Some(Given::Deny { reason }),
        (Some(given), None, true) => Some(given),
        (None, None, false) => Some(Given::Replies(replies)),
        _ => None,
    }
}

/// Whether `explain` is asked as the server answers it: of a session, by
/// its name.
fn explains(args: &[String]) -> bool {
    match args {
        [session] => !session.starts_with('-'),
        [a, b] => {
            let session = match (a.as_str(), b.as_str()) {
                ("--json", session) | (session, "--json") => session,
                _ => return false,
            };
            !session.starts_with('-')
        }
        _ => false,
    }
}

/// How long `adroit <args>` may wait for a session, when it is a wait.
pub fn waits_for(args: &[String]) -> Option<Duration> {
    match args.split_first() {
        Some((session, rest)) if session == "session" => match parse(rest)?.0 {
            Asked::Wait { timeout, .. } => Some(timeout),
            Asked::Watch { .. } => Some(PATIENCE),
            _ => None,
        },
        _ => None,
    }
}

/// What a start that gave `started` prints, as `json` asks.
fn printed(started: &Started, json: bool) -> String {
    match json {
        true => serde_json::to_string(started).expect("a started session is serializable"),
        false => started.name.clone(),
    }
}

/// `adroit session <args>`, linked to `target`. Returns the process exit
/// code.
pub fn cli(args: &[String], target: &Target) -> i32 {
    let forwarded = || {
        let mut ask = vec!["session".to_string()];
        ask.extend(args.iter().cloned());
        ask
    };
    match args.split_first() {
        Some((op, rest)) if op == "explain" => {
            if !explains(rest) {
                eprintln!("{EXPLAIN_USAGE}");
                return 2;
            }
            return target.run_command(forwarded(), None);
        }
        Some((op, rest)) if op == "start" => {
            let Some(asked) = parse_start(rest) else {
                eprintln!("{START_USAGE}");
                return 2;
            };
            return start(asked, forwarded(), target);
        }
        _ => {}
    }
    let Some((asked, _)) = parse(args) else {
        eprintln!("{START_USAGE}\n{EXPLAIN_USAGE}\n{USAGE}");
        return 2;
    };
    let acting = target.acting().is_some();
    if let Asked::Steer { .. } = asked {
        if acting {
            eprintln!("adroit: a session cannot answer or stop another");
            return 1;
        }
        // The key comes on standard input: an argument or a variable of a
        // process is read by others.
        return match std::io::read_to_string(std::io::stdin()) {
            Ok(key) => target.run_command(forwarded(), Some(key)),
            Err(e) => crate::cli::failed(format!("cannot read the key: {e}"), 1),
        };
    }
    if let Asked::Watch { since, once: false } = asked {
        return watch(since, target);
    }
    let mut input = None;
    let asks = match &asked {
        Asked::Send { prompt, .. } => Some(prompt),
        Asked::Resume {
            from: Some(_),
            prompt,
            ..
        } => Some(prompt),
        _ => None,
    };
    if let Some(prompt) = asks {
        if acting {
            eprintln!(
                "adroit: a session asks another for work with the `request` tool, and tells it what it should know with the `send` tool"
            );
            return 1;
        }
        if prompt.is_none() {
            match std::io::read_to_string(std::io::stdin()) {
                Ok(read) => input = Some(read),
                Err(e) => return crate::cli::failed(format!("cannot read the prompt: {e}"), 1),
            }
        }
    }
    target.run_command(forwarded(), input)
}

/// `adroit session start`: run by the server for a person or a program, or
/// asked of it as the session this runs in, which then opened it.
fn start(asked: Start, forwarded: Vec<String>, target: &Target) -> i32 {
    let input = match &asked.prompt {
        Some(_) => None,
        None => {
            let mut prompt = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut prompt) {
                return crate::cli::failed(format!("cannot read the prompt: {e}"), 1);
            }
            Some(prompt)
        }
    };
    let Some(acting) = target.acting() else {
        return target.run_command(forwarded, input);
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
                permissions: Some(prepared.asked.permissions),
                name: prepared.asked.name,
                background: prepared.asked.background,
            });
            crate::cli::block_on(async { acting.ask_for::<Started>(command).await })
                .map_err(Failure::Run)
        });
    match started {
        Ok(started) => {
            println!("{}", printed(&started, json));
            0
        }
        Err(Failure::Asked(text)) => crate::cli::failed(text, 2),
        Err(Failure::Run(text)) => crate::cli::failed(text, 1),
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

/// `asked`, as run in `cwd` with `input` on its standard input: its custom
/// permissions read, its prompt taken and the folder it starts in found.
fn prepared(
    mut asked: Start,
    input: Option<String>,
    cwd: &std::path::Path,
) -> Result<Prepared, Failure> {
    if let Some(path) = &asked.permissions_file {
        let permissions = std::fs::read_to_string(cwd.join(path))
            .map_err(|e| e.to_string())
            .and_then(|text| {
                serde_json::from_str::<CustomPermissions>(&text).map_err(|e| e.to_string())
            })
            .map_err(|e| Failure::Asked(format!("cannot read custom permissions: {e}")))?;
        asked.permissions = AgentPermissions::Custom(Box::new(permissions));
    }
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

/// Changes told at once, and where to go on from.
#[derive(Debug, PartialEq, Deserialize)]
struct Told {
    events: Vec<Value>,
    next: i64,
    /// Whether changes since were let go of before they were asked for.
    missed: bool,
}

/// The lines a watch prints of `told`.
fn lines(told: &Told) -> Vec<String> {
    let missed = told
        .missed
        .then(|| serde_json::json!({"missed": true, "next": told.next}).to_string());
    missed
        .into_iter()
        .chain(told.events.iter().map(Value::to_string))
        .collect()
}

/// Prints each change as it comes, from after `since`, until what reads them
/// goes. Returns the process exit code.
fn watch(mut since: Option<i64>, target: &Target) -> i32 {
    let mut away = false;
    loop {
        let mut ask = vec!["session".to_string(), "watch".into(), "--once".into()];
        if let Some(from) = since {
            ask.extend(["--since".to_string(), from.to_string()]);
        }
        let told = target
            .ran(ask, None)
            .map_err(|unanswered| unanswered.text().to_string())
            .and_then(|ran| match ran.code {
                0 => serde_json::from_str::<Told>(&ran.stdout).map_err(|e| e.to_string()),
                _ => Err(ran.stderr),
            });
        match told {
            Ok(told) => {
                away = false;
                since = Some(told.next);
                let mut out = std::io::stdout().lock();
                for line in lines(&told) {
                    if writeln!(out, "{line}").is_err() {
                        return 0;
                    }
                }
                if out.flush().is_err() {
                    return 0;
                }
            }
            Err(error) => {
                if !std::mem::replace(&mut away, true) {
                    eprintln!("adroit: {error}; trying again");
                }
                std::thread::sleep(AGAIN);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn asked(words: &[&str]) -> Option<Asked> {
        parse(&args(words)).map(|(asked, _)| asked)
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
                permissions: AgentPermissions::ReadOnly,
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
            AgentPermissions::Custom(_)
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
    fn each_operation_takes_its_own_options_and_no_other() {
        assert_eq!(
            parse(&args(&["list", "--dir", "/src", "--ended", "--json"])),
            Some((
                Asked::List {
                    dir: Some("/src".into()),
                    ended: true
                },
                true
            ))
        );
        assert_eq!(
            asked(&["show", "wwdc", "--turns", "3"]),
            Some(Asked::Show {
                session: "wwdc".into(),
                turns: 3
            })
        );
        assert_eq!(
            asked(&["send", "wwdc", "--from", "Famulen", "--", "go", "--json"]),
            Some(Asked::Send {
                session: "wwdc".into(),
                from: "Famulen".into(),
                prompt: Some("go --json".into())
            })
        );
        assert_eq!(
            asked(&["wait", "wwdc"]),
            Some(Asked::Wait {
                session: "wwdc".into(),
                timeout: WAIT
            })
        );
        for wrong in [
            &["list", "wwdc"][..],
            &["list", "--turns", "1"],
            &["show"],
            &["show", "a", "b"],
            &["show", "a", "--turns", "21"],
            &["send", "wwdc", "--", "go"],
            &["send", "--from", "Famulen", "--", "go"],
            &["wait", "wwdc", "--timeout", "0"],
            &["wait", "wwdc", "--from", "x"],
            &["watch", "wwdc"],
            &["watch", "--since", "-1"],
            &["answer", "wwdc"],
            &["interrupt"],
            &["end", "wwdc", "--allow"],
            &["resume"],
            &["resume", "wwdc", "--", "go"],
            &["open"],
            &["profiles", "wwdc"],
        ] {
            assert_eq!(asked(wrong), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_watch_goes_on_from_the_change_named_until_stopped_unless_asked_once() {
        assert_eq!(
            asked(&["watch", "--since", "4"]),
            Some(Asked::Watch {
                since: Some(4),
                once: false
            })
        );
        assert_eq!(
            asked(&["watch", "--once"]),
            Some(Asked::Watch {
                since: None,
                once: true
            })
        );
    }

    #[test]
    fn a_session_is_resumed_alone_or_with_a_request_its_sender_names() {
        let resume = |from: Option<&str>, prompt: Option<&str>| {
            Some(Asked::Resume {
                session: "wwdc".into(),
                from: from.map(String::from),
                prompt: prompt.map(String::from),
            })
        };
        assert_eq!(asked(&["resume", "wwdc"]), resume(None, None));
        assert_eq!(
            asked(&["resume", "wwdc", "--from", "Famulen", "--", "go", "on"]),
            resume(Some("Famulen"), Some("go on"))
        );
        assert_eq!(asked(&["profiles"]), Some(Asked::Profiles));
        assert_eq!(
            asked(&["changes", "wwdc"]),
            Some(Asked::Changes {
                session: "wwdc".into()
            })
        );
    }

    #[test]
    fn an_answer_names_its_question_and_gives_one_answer() {
        let id = MessageId::new();
        let text = id.to_string();
        let given = |rest: &[&str]| {
            let words = [&["answer", "wwdc", "--question", &text][..], rest].concat();
            match asked(&words) {
                Some(Asked::Steer {
                    act: Act::Answer { question, given },
                    ..
                }) if question == id => Some(given),
                _ => None,
            }
        };
        assert_eq!(given(&["--allow"]), Some(Given::Allow));
        assert_eq!(
            given(&["--deny", "--reason", "not now"]),
            Some(Given::Deny {
                reason: Some("not now".into())
            })
        );
        assert_eq!(
            given(&["--reply", "Red", "--reply", "--big"]),
            Some(Given::Replies(vec!["Red".into(), "--big".into()]))
        );
        for wrong in [
            &[][..],
            &["--allow", "--deny"],
            &["--allow", "--reason", "x"],
            &["--allow", "--reply", "x"],
            &["--deny", "--reply", "x"],
            &["--reason", "x"],
        ] {
            assert_eq!(given(wrong), None, "{wrong:?}");
        }
        assert_eq!(asked(&["answer", "wwdc", "--allow"]), None);
        assert_eq!(
            asked(&["answer", "wwdc", "--question", "x", "--allow"]),
            None
        );
    }

    #[test]
    fn a_session_is_explained_by_the_server_by_its_name() {
        assert!(explains(&args(&["wwdc"])));
        assert!(explains(&args(&["wwdc", "--json"])));
        assert!(explains(&args(&["--json", "wwdc"])));
        assert!(!explains(&args(&[])));
        assert!(!explains(&args(&[
            "--file",
            "screen.txt",
            "--agent",
            "claude"
        ])));
        assert!(!explains(&args(&["a", "b"])));
    }

    #[test]
    fn only_a_wait_waits() {
        assert_eq!(
            waits_for(&args(&["session", "wait", "a", "--timeout", "5"])),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            waits_for(&args(&["session", "watch", "--once"])),
            Some(PATIENCE)
        );
        assert_eq!(waits_for(&args(&["session", "show", "a"])), None);
        assert_eq!(waits_for(&args(&["terminal", "wait", "a"])), None);
    }

    #[test]
    fn a_watch_says_what_it_missed_before_the_changes_it_was_told() {
        let told = Told {
            events: vec![serde_json::json!({"seq": 5, "state": "idle"})],
            next: 5,
            missed: true,
        };
        assert_eq!(
            lines(&told),
            vec![
                r#"{"missed":true,"next":5}"#.to_string(),
                r#"{"seq":5,"state":"idle"}"#.to_string(),
            ]
        );
    }
}
