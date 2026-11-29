//! What the `adroit` command was asked to do, and running it.

use crate::delegation::Acting;
use crate::env;
use crate::work::{self, Ran, Unanswered};

pub const USAGE: &str = "usage: adroit [--env <name>] session …\n       adroit [--env <name>] terminal …\n       adroit [--env <name>] drive …\n       adroit env list|pair|forget …\n       adroit --version";

/// What `adroit` does, by its arguments.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Version,
    Session(Vec<String>),
    Terminal(Vec<String>),
    Drive(Vec<String>),
    Env(Vec<String>),
}

/// The environment `args` name with `--env` ahead of the command, and the
/// command they ask for; why not, when they name one otherwise or ask for
/// nothing `adroit` knows.
pub fn parse(args: &[String]) -> Result<(Option<String>, Command), String> {
    const MISUSED: &str = "--env <name> names, once, the environment a command links to";
    let (environment, rest) = match args {
        [flag, name, rest @ ..] if flag == "--env" => (Some(name.clone()), rest),
        [flag, rest @ ..] if flag.starts_with("--env=") => {
            (Some(flag["--env=".len()..].to_string()), rest)
        }
        [flag, ..] if flag == "--env" => return Err(MISUSED.into()),
        _ => (None, args),
    };
    if environment.as_deref().is_some_and(str::is_empty) {
        return Err(MISUSED.into());
    }
    let command = match rest.split_first() {
        Some((word, [])) if word == "--version" || word == "version" => Command::Version,
        Some((word, rest)) if word == "session" => Command::Session(rest.to_vec()),
        Some((word, rest)) if word == "terminal" => Command::Terminal(rest.to_vec()),
        Some((word, rest)) if word == "drive" => Command::Drive(rest.to_vec()),
        Some((word, rest)) if word == "env" => Command::Env(rest.to_vec()),
        _ => return Err(USAGE.into()),
    };
    match (&environment, &command) {
        (Some(_), Command::Version | Command::Env(_)) => Err(MISUSED.into()),
        _ => Ok((environment, command)),
    }
}

/// The environment a command links to, by the name it was given, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub environment: Option<String>,
}

impl Target {
    /// Whether the command links to the server on this machine, the one the
    /// session it may run in belongs to.
    pub fn local(&self) -> bool {
        let named = self
            .environment
            .clone()
            .or_else(|| std::env::var(env::ENV_VAR).ok().filter(|n| !n.is_empty()));
        matches!(named.as_deref(), None | Some(env::LOCAL))
    }

    /// The session this command runs in and acts as; none outside one, or
    /// where it names another environment than the local one, whose server
    /// knows no session of this machine.
    pub fn acting(&self) -> Option<Acting> {
        self.local()
            .then(|| Acting::of(|name| std::env::var(name).ok()))
            .flatten()
    }

    /// What `work` comes to on a link to the chosen environment's server.
    pub fn linked<T, F>(
        &self,
        work: impl FnOnce(adroit_link::Connection) -> F,
    ) -> Result<T, Unanswered>
    where
        F: std::future::Future<Output = Result<T, Unanswered>>,
    {
        let failed = Unanswered::Failed;
        let places = env::Places::of_user();
        let environment = env::chosen(self.environment.as_deref(), &places).map_err(failed)?;
        let identity = places.identity().map_err(failed)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| failed(e.to_string()))?;
        runtime.block_on(async {
            let link = env::connect(&environment, &identity)
                .await
                .map_err(failed)?;
            work(link).await
        })
    }

    /// `adroit <args>` as the server ran it, with `input` on its standard
    /// input, in the folder this runs in.
    pub fn ran(&self, args: Vec<String>, input: Option<String>) -> Result<Ran, Unanswered> {
        let cwd = std::env::current_dir().map_err(|e| Unanswered::Failed(e.to_string()))?;
        let waits = crate::terminal::waits_for(&args).or_else(|| crate::session::waits_for(&args));
        let scoped = self.local();
        self.linked(|link| async move { work::ran(&link, args, cwd, input, waits, scoped).await })
    }

    /// [`Target::ran`], said as the command says it. Returns the process exit
    /// code.
    pub fn run_command(&self, args: Vec<String>, input: Option<String>) -> i32 {
        match self.ran(args, input) {
            Ok(Ran {
                stdout,
                stderr,
                code,
            }) => {
                if !stdout.is_empty() {
                    println!("{stdout}");
                }
                if !stderr.is_empty() {
                    eprintln!("adroit: {stderr}");
                }
                code
            }
            Err(unanswered) => failed(unanswered.text(), unanswered.code()),
        }
    }
}

/// `adroit <args>`. Returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let (environment, command) = match parse(args) {
        Ok(parsed) => parsed,
        Err(text) => {
            eprintln!("{text}");
            return 2;
        }
    };
    match command {
        Command::Version => {
            println!("adroit {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Command::Session(rest) => crate::session::cli(&rest, &Target { environment }),
        Command::Terminal(rest) => crate::terminal::cli(&rest, &Target { environment }),
        Command::Drive(rest) => crate::drive::command::cli(&rest, &Target { environment }),
        Command::Env(rest) => env_cli(&rest),
    }
}

fn env_cli(args: &[String]) -> i32 {
    use env::command::{Asked, USAGE, forget, listed, pair, this_machine};
    let Some(asked) = env::command::parse(args) else {
        eprintln!("{USAGE}");
        return 2;
    };
    let places = env::Places::of_user();
    let done = match asked {
        Asked::List { json } => {
            env::Environments::load(&places.environments).map(|kept| listed(&places, &kept, json))
        }
        Asked::Forget { name } => forget(&places, &name),
        Asked::Pair {
            address,
            name,
            client,
        } => {
            let client = client.unwrap_or_else(this_machine);
            let code = adroit_link::PairingCode::generate();
            block_on(pair(&places, &address, name, &client, code, |line| {
                println!("{line}")
            }))
        }
    };
    told(done)
}

/// `result` said, as a command that ends says it: what it did on standard
/// output, or why it failed on standard error. Returns the exit code.
pub fn told(result: Result<String, String>) -> i32 {
    match result {
        Ok(text) => {
            if !text.is_empty() {
                println!("{text}");
            }
            0
        }
        Err(text) => failed(text, 1),
    }
}

/// The exit code `code` of a command that failed, with `error` said on
/// standard error.
pub fn failed(error: impl std::fmt::Display, code: i32) -> i32 {
    eprintln!("adroit: {error}");
    code
}

/// `work` run to its end on a runtime of this thread alone, as a command
/// that asks something and ends runs it.
pub fn block_on<T, F: std::future::Future<Output = Result<T, String>>>(
    work: F,
) -> Result<T, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(work)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn an_environment_is_named_once_ahead_of_a_command_that_links() {
        assert_eq!(parse(&args(&["--version"])), Ok((None, Command::Version)));
        assert_eq!(
            parse(&args(&["env", "list"])),
            Ok((None, Command::Env(args(&["list"]))))
        );
        assert!(parse(&args(&["--env", "work", "env", "list"])).is_err());
        assert!(parse(&args(&["--env"])).is_err());
        assert!(parse(&args(&["--env=", "env", "list"])).is_err());
        assert!(parse(&args(&[])).is_err());
        assert!(parse(&args(&["window"])).is_err());
    }
}
