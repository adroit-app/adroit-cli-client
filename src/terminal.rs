//! `adroit terminal …`: start, list, read, wait on, type into and stop the
//! terminals of the environment's server. The server runs each command; a
//! terminal started from a session is named here as opened beside it.

use std::path::PathBuf;
use std::time::Duration;

use adroit_model::{Key, SessionId, TerminalProgram, TerminalResourceId};

use crate::cli::Target;
use crate::delegation::{Caller, Command};

pub const USAGE: &str = "usage: adroit terminal start [--program shell|neovim] [--dir PATH] [--name NAME] [--background] [--json]\n       adroit terminal start --program command [--dir PATH] [--name NAME] [--background] [--json] -- PROGRAM [ARGS...]\n       adroit terminal list [--json]\n       adroit terminal input --terminal ID [--text TEXT | --paste TEXT | --keys KEY...]... [--json]\n       adroit terminal screen|stop --terminal ID [--json]\n       adroit terminal wait --terminal ID (--text TEXT | --regex REGEX) [--timeout SECS] [--new] [--json]";

const WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// What a wait looks for in a line.
#[derive(Debug)]
enum Pattern {
    /// Found anywhere in the line, as it is written.
    Text(String),
    Regex(regex::Regex),
}

impl PartialEq for Pattern {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Regex(a), Self::Regex(b)) => a.as_str() == b.as_str(),
            _ => false,
        }
    }
}

impl Eq for Pattern {}

#[derive(Debug, PartialEq, Eq)]
struct Wait {
    resource: TerminalResourceId,
    pattern: Pattern,
    timeout: Duration,
    /// Only output that was not there when the wait began counts.
    new: bool,
}

/// What `input` sends, in order.
#[derive(Debug, PartialEq, Eq)]
enum Input {
    Text(String),
    Paste(String),
    Key(Key),
}

#[derive(Debug, PartialEq, Eq)]
enum Operation {
    List,
    Screen(TerminalResourceId),
    Wait(Wait),
    Input(TerminalResourceId, Vec<Input>),
    Stop(TerminalResourceId),
    Start {
        program: TerminalProgram,
        dir: Option<PathBuf>,
        name: Option<String>,
        command: Vec<String>,
        /// Only listed, never opened in a window.
        background: bool,
        opener: Option<SessionId>,
    },
}

/// A key written as the keys file writes it, as the window sends it; `None`
/// for one that never reaches a program.
fn key(text: &str) -> Option<Input> {
    let key = adroit_model::Chord::parse(text).ok()?.key();
    (!key.meta).then_some(Input::Key(key))
}

fn parse(args: &[String]) -> Option<(Operation, bool)> {
    let (command, rest) = args.split_first()?;
    let mut json = false;
    let mut resource = None;
    let mut program = TerminalProgram::Shell;
    let mut dir = None;
    let mut name = None;
    let mut input = Vec::new();
    let mut argv = None;
    let mut background = false;
    let mut opener = None;
    let mut pattern = None;
    let mut timeout = None;
    let mut new = false;
    let mut rest = rest.iter().peekable();
    while let Some(flag) = rest.next() {
        match (command.as_str(), flag.as_str()) {
            (_, "--json") if !json => json = true,
            ("screen" | "stop" | "input" | "wait", "--terminal") if resource.is_none() => {
                resource = Some(rest.next()?.parse().ok()?)
            }
            ("wait", "--text") if pattern.is_none() => {
                pattern = Some(Pattern::Text(rest.next()?.clone()))
            }
            ("wait", "--regex") if pattern.is_none() => {
                pattern = Some(Pattern::Regex(regex::Regex::new(rest.next()?).ok()?))
            }
            ("wait", "--timeout") if timeout.is_none() => {
                let secs = rest.next()?.parse::<u64>().ok().filter(|s| *s > 0)?;
                timeout = Some(Duration::from_secs(secs));
            }
            ("wait", "--new") if !new => new = true,
            ("input", "--text") => input.push(Input::Text(rest.next()?.clone())),
            ("input", "--paste") => input.push(Input::Paste(rest.next()?.clone())),
            ("input", "--keys") => {
                let mut any = false;
                while let Some(k) = rest.next_if(|k| !k.starts_with("--")) {
                    input.push(key(k)?);
                    any = true;
                }
                if !any {
                    return None;
                }
            }
            ("start", "--program") => {
                program = match rest.next()?.as_str() {
                    "shell" => TerminalProgram::Shell,
                    "neovim" => TerminalProgram::Neovim,
                    "command" => TerminalProgram::Command,
                    _ => return None,
                }
            }
            ("start", "--dir") if dir.is_none() => dir = Some(rest.next()?.into()),
            ("start", "--name") if name.is_none() => name = Some(rest.next()?.clone()),
            ("start", "--background") if !background => background = true,
            ("start", "--opener") if opener.is_none() => opener = Some(rest.next()?.parse().ok()?),
            ("start", "--") => {
                argv = Some(rest.by_ref().cloned().collect::<Vec<_>>());
            }
            _ => return None,
        }
    }
    let operation = match command.as_str() {
        "list" => Operation::List,
        "screen" => Operation::Screen(resource?),
        "wait" => Operation::Wait(Wait {
            resource: resource?,
            pattern: pattern?,
            timeout: timeout.unwrap_or(WAIT_TIMEOUT),
            new,
        }),
        "input" if !input.is_empty() => Operation::Input(resource?, input),
        "stop" => Operation::Stop(resource?),
        "start" => {
            let command = match (program, argv) {
                (TerminalProgram::Command, Some(argv)) if !argv.is_empty() => argv,
                (TerminalProgram::Command, _) | (_, Some(_)) => return None,
                (_, None) => Vec::new(),
            };
            Operation::Start {
                program,
                dir,
                name,
                command,
                background,
                opener,
            }
        }
        _ => return None,
    };
    Some((operation, json))
}

/// How long `adroit <args>` may wait for a terminal's output, when it is a
/// wait.
pub fn waits_for(args: &[String]) -> Option<Duration> {
    match args.split_first() {
        Some((terminal, rest)) if terminal == "terminal" => match parse(rest)?.0 {
            Operation::Wait(wait) => Some(wait.timeout),
            _ => None,
        },
        _ => None,
    }
}

/// What a refused `adroit terminal <args>` prints: the usage, after the
/// reason when the reason is a `--regex` that does not compile, which the
/// usage alone cannot show.
fn refusal(args: &[String]) -> String {
    let wait = args.first().is_some_and(|operation| operation == "wait");
    let reason = args
        .windows(2)
        .filter(|pair| wait && pair[0] == "--regex")
        .find_map(|pair| regex::Regex::new(&pair[1]).err().map(|e| (&pair[1], e)));
    match reason {
        Some((regex, error)) => format!("--regex {regex}: {error}\n{USAGE}"),
        None => USAGE.into(),
    }
}

/// `adroit terminal <args>`, run by the server of `target`. Returns the
/// process exit code.
pub fn cli(args: &[String], target: &Target) -> i32 {
    let opener = || match target.acting() {
        None => Ok(None),
        Some(acting) => crate::cli::block_on(async {
            acting
                .ask_for::<Caller>(Command::Context)
                .await
                .map(|caller| caller.id.to_string())
        })
        .map(Some),
    };
    match asked_as(args, opener) {
        Ok(ask) => target.run_command(ask, None),
        Err(code) => code,
    }
}

/// What `adroit terminal <args>` asks the server, naming the session it runs
/// in, by `opener`, for a terminal to be opened beside it; or the exit code
/// it ends with, having said why. Only the command names that session.
fn asked_as(
    args: &[String],
    opener: impl FnOnce() -> Result<Option<String>, String>,
) -> Result<Vec<String>, i32> {
    let Some((operation, _)) = parse(args) else {
        eprintln!("{}", refusal(args));
        return Err(2);
    };
    let named = match operation {
        Operation::Start {
            opener: Some(_), ..
        } => {
            eprintln!("{USAGE}");
            return Err(2);
        }
        Operation::Start {
            background: false, ..
        } => match opener() {
            Ok(Some(id)) => vec!["--opener".to_string(), id],
            Ok(None) => Vec::new(),
            Err(error) => {
                eprintln!("adroit: {error}");
                return Err(2);
            }
        },
        _ => Vec::new(),
    };
    let (command, rest) = args.split_first().expect("parsed");
    Ok(["terminal".to_string(), command.clone()]
        .into_iter()
        .chain(named)
        .chain(rest.iter().cloned())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn waiting(words: &[&str]) -> Option<Wait> {
        match parse(&args(words))?.0 {
            Operation::Wait(wait) => Some(wait),
            _ => None,
        }
    }

    fn keyed(text: &str) -> Input {
        Input::Key(adroit_model::Chord::parse(text).unwrap().key())
    }

    #[test]
    fn screen_and_stop_address_a_resource_and_never_guess_from_a_name_or_cwd() {
        let id = TerminalResourceId::new();
        let given = [
            "screen".into(),
            "--terminal".into(),
            id.to_string(),
            "--json".into(),
        ];
        assert_eq!(parse(&given), Some((Operation::Screen(id), true)));
        assert_eq!(parse(&args(&["screen", "server"])), None);
        assert_eq!(parse(&args(&["stop"])), None);
    }

    #[test]
    fn wait_takes_a_text_or_a_regex_and_waits_a_minute_unless_told() {
        let id = TerminalResourceId::new();
        let id_text = id.to_string();
        assert_eq!(
            parse(&args(&["wait", "--terminal", &id_text, "--text", "ready"])),
            Some((
                Operation::Wait(Wait {
                    resource: id,
                    pattern: Pattern::Text("ready".into()),
                    timeout: Duration::from_secs(60),
                    new: false,
                }),
                false
            ))
        );
        let told = waiting(&[
            "wait",
            "--terminal",
            &id_text,
            "--regex",
            "listening on :[0-9]+",
            "--timeout",
            "5",
            "--new",
            "--json",
        ])
        .unwrap();
        assert_eq!(told.timeout, Duration::from_secs(5));
        assert!(told.new);
        assert_eq!(
            told.pattern,
            Pattern::Regex(regex::Regex::new("listening on :[0-9]+").unwrap())
        );
    }

    #[test]
    fn a_refusal_says_why_a_regex_does_not_compile_before_the_usage() {
        let refused = refusal(&args(&["wait", "--terminal", "x", "--regex", "("]));
        assert!(refused.starts_with("--regex (: "), "{refused}");
        assert!(refused.ends_with(USAGE), "{refused}");
        assert_eq!(refusal(&args(&["wait", "--text", "("])), USAGE);
        assert_eq!(refusal(&args(&["screen"])), USAGE);
    }

    #[test]
    fn wait_refuses_what_says_no_single_pattern_or_no_positive_timeout() {
        let id = TerminalResourceId::new().to_string();
        let wait = |rest: &[&str]| {
            let mut words = vec!["wait", "--terminal", &id];
            words.extend(rest);
            waiting(&words)
        };
        assert!(wait(&["--text", "a"]).is_some());
        assert!(wait(&[]).is_none());
        assert!(wait(&["--text", "a", "--regex", "b"]).is_none());
        assert!(wait(&["--text", "a", "--text", "b"]).is_none());
        assert!(wait(&["--regex", "("]).is_none());
        assert!(wait(&["--text", "a", "--timeout", "0"]).is_none());
        assert!(wait(&["--text", "a", "--timeout", "soon"]).is_none());
        assert!(wait(&["--text", "a", "--new", "--new"]).is_none());
        assert!(waiting(&["wait", "--text", "a"]).is_none());
    }

    #[test]
    fn only_a_wait_is_given_longer_than_a_command_and_as_long_as_it_waits() {
        let id = TerminalResourceId::new().to_string();
        assert_eq!(
            waits_for(&args(&[
                "terminal",
                "wait",
                "--terminal",
                &id,
                "--text",
                "a",
                "--timeout",
                "300"
            ])),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            waits_for(&args(&["terminal", "screen", "--terminal", &id])),
            None
        );
        assert_eq!(waits_for(&args(&["wait", "--terminal", &id])), None);
    }

    #[test]
    fn input_sends_text_pastes_and_keys_in_the_order_given() {
        let id = TerminalResourceId::new();
        let id_text = id.to_string();
        let parsed = parse(&args(&[
            "input",
            "--terminal",
            &id_text,
            "--text",
            "hi",
            "--keys",
            "Tab",
            "Shift+Tab",
            "Ctrl+g",
            "--paste",
            "a\nb",
            "--keys",
            "Enter",
            "--json",
        ]));
        assert_eq!(
            parsed,
            Some((
                Operation::Input(
                    id,
                    vec![
                        Input::Text("hi".into()),
                        keyed("Tab"),
                        keyed("Shift+Tab"),
                        keyed("Ctrl+g"),
                        Input::Paste("a\nb".into()),
                        keyed("Enter"),
                    ]
                ),
                true
            ))
        );
    }

    #[test]
    fn input_names_keys_as_the_keys_file_does_and_refuses_what_never_reaches_a_program() {
        let id = TerminalResourceId::new().to_string();
        let input = |rest: &[&str]| {
            let mut words = vec!["input", "--terminal", &id];
            words.extend(rest);
            parse(&args(&words))
        };
        assert!(input(&["--keys", "Escape", "Space", "G", "F5", "ArrowUp"]).is_some());
        assert_eq!(input(&["--keys", "Return"]), None);
        assert_eq!(input(&["--keys", "Cmd+c"]), None);
        assert_eq!(input(&["--keys"]), None);
        assert_eq!(input(&["--text"]), None);
        assert_eq!(input(&[]), None);
        assert_eq!(parse(&args(&["input", "--text", "hi"])), None);
    }

    #[test]
    fn a_command_terminal_takes_its_program_and_arguments_after_a_double_dash() {
        let parsed = parse(&args(&[
            "start",
            "--program",
            "command",
            "--dir",
            "/src",
            "--",
            "claude",
            "--debug",
        ]));
        assert_eq!(
            parsed,
            Some((
                Operation::Start {
                    program: TerminalProgram::Command,
                    dir: Some("/src".into()),
                    name: None,
                    command: args(&["claude", "--debug"]),
                    background: false,
                    opener: None,
                },
                false
            ))
        );
        assert_eq!(parse(&args(&["start", "--program", "command"])), None);
        assert_eq!(parse(&args(&["start", "--program", "command", "--"])), None);
        assert_eq!(parse(&args(&["start", "--", "claude"])), None);
    }

    #[test]
    fn a_terminal_can_be_started_in_the_background_or_beside_the_session_that_started_it() {
        let opener = SessionId::new();
        let opener_text = opener.to_string();
        let started = |words: &[&str]| match parse(&args(words)) {
            Some((
                Operation::Start {
                    background, opener, ..
                },
                _,
            )) => Some((background, opener)),
            _ => None,
        };
        assert_eq!(
            started(&[
                "start",
                "--program",
                "command",
                "--background",
                "--",
                "sleep",
                "1"
            ]),
            Some((true, None))
        );
        assert_eq!(
            started(&["start", "--opener", &opener_text]),
            Some((false, Some(opener)))
        );
        assert_eq!(started(&["start"]), Some((false, None)));
        assert_eq!(started(&["start", "--background", "--background"]), None);
        assert_eq!(started(&["start", "--show"]), None);
        assert_eq!(parse(&args(&["screen", "--background"])), None);
    }

    #[test]
    fn only_the_command_names_the_session_a_terminal_opens_beside() {
        let opener = SessionId::new().to_string();
        let given = args(&["start", "--opener", &opener]);
        assert!(matches!(asked_as(&given, || unreachable!()), Err(2)));
        let asked = asked_as(&args(&["start", "--program", "command", "--", "x"]), || {
            Ok(Some(opener.clone()))
        });
        assert_eq!(
            asked.ok(),
            Some(args(&[
                "terminal",
                "start",
                "--opener",
                &opener,
                "--program",
                "command",
                "--",
                "x"
            ]))
        );
        let outside = asked_as(&args(&["start"]), || Ok(None));
        assert_eq!(outside.ok(), Some(args(&["terminal", "start"])));
        let background = asked_as(&args(&["start", "--background"]), || unreachable!());
        assert_eq!(
            background.ok(),
            Some(args(&["terminal", "start", "--background"]))
        );
        let refused = asked_as(&args(&["start"]), || Err("unreachable host".into()));
        assert!(matches!(refused, Err(2)));
        let plain = asked_as(&args(&["list"]), || unreachable!());
        assert_eq!(plain.ok(), Some(args(&["terminal", "list"])));
    }
}
