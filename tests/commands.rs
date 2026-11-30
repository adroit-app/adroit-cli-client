//! The `adroit` command run as a person or a session runs it, linked to a
//! server faked in this process: the local one on its Unix socket, or a
//! paired one over TCP.
#![cfg(unix)]

mod support;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use adroit_link::Identity;
use adroit_model::AgentPermissions;
use adroit_protocol::{
    Answer, Delivery, EventKind, FileDiff, Reply, SessionEvent, SessionRequest, SessionSummary,
};
use support::{FakeHost, Script, serve_local, serve_remote};

/// This user's folders for one test: the client's configuration and state,
/// and the local server's state folder in them.
struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config")
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    /// Where the local server keeps its key and socket.
    fn server(&self) -> PathBuf {
        self.state().join("adroit").join("remote")
    }

    /// The key the CLI links with, made now as it would make it.
    fn client(&self) -> Identity {
        Identity::load_or_create(self.state().join("adroit/cli/client.key")).unwrap()
    }

    fn adroit(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_adroit"));
        command
            .args(args)
            .env("XDG_CONFIG_HOME", self.config())
            .env("XDG_STATE_HOME", self.state())
            .env_remove("ADROIT_INSTANCE")
            .env_remove("ADROIT_ENV")
            .env_remove("ADROIT_ENVIRONMENT")
            .env_remove("ADROIT_DELEGATION_TOKEN")
            .env_remove("ADROIT_DELEGATION_ROOT")
            .current_dir(self.dir.path());
        command
    }
}

/// `command` run to its end off the runtime, with `input` on its standard
/// input.
async fn run(mut command: Command, input: &str) -> Output {
    let input = input.to_string();
    tokio::task::spawn_blocking(move || {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    })
    .await
    .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim_end().to_string()
}

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

/// A session id a caller may pick: a v4 UUID.
const NEW_ID: &str = "0b6f9b2e-6c1a-4d7e-9f3a-2c8d5e1b7a40";

#[tokio::test(flavor = "multi_thread")]
async fn a_command_is_run_by_the_local_server_unless_another_is_named() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;

    let out = run(home.adroit(&["terminal", "list", "--json"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "terminal list --json");
    let cwd = std::fs::canonicalize(home.dir.path()).unwrap();
    let ran = host.ran();
    assert_eq!(ran.len(), 1);
    assert_eq!(ran[0].0, args(&["terminal", "list", "--json"]));
    assert_eq!(std::fs::canonicalize(&ran[0].1).unwrap(), cwd);

    let out = run(home.adroit(&["--env", "local", "session", "list"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("s1\t"),
        "{}",
        text(&out.stdout)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_server_wrote_and_its_exit_status_are_the_command_s_own() {
    fn failing(_: &[String], _: &Path, _: Option<&str>) -> Answer {
        Answer::Ran {
            stdout: "partly".into(),
            stderr: "no terminal is named x".into(),
            code: 4,
        }
    }
    let home = Home::new();
    let host = FakeHost::new(Script {
        answer: failing,
        ..Script::default()
    });
    let _served = serve_local(host, &home.server()).await;
    let out = run(home.adroit(&["terminal", "list"]), "").await;
    assert_eq!(out.status.code(), Some(4));
    assert_eq!(text(&out.stdout), "partly");
    assert_eq!(text(&out.stderr), "adroit: no terminal is named x");
}

#[tokio::test(flavor = "multi_thread")]
async fn what_the_command_does_not_take_is_refused_before_the_server_is_asked() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    for wrong in [
        &["session", "show"][..],
        &["session", "start", "--agent", "other"],
        &["session", "start", "--worktree", "--", "go"],
        &["session", "open", "api"],
        &["session", "explain", "api"],
        &["session", "profiles"],
        &["terminal", "screen", "--terminal", "not-an-id"],
        &["terminal", "wait", "--terminal", "x", "--regex", "("],
        &["drive", "list"],
        &["--env"],
        &["window"],
    ] {
        let out = run(home.adroit(wrong), "").await;
        assert_eq!(out.status.code(), Some(2), "{wrong:?}");
        assert!(
            ["usage", "--", "adroit session"]
                .iter()
                .any(|said| text(&out.stderr).contains(said)),
            "{wrong:?}: {}",
            text(&out.stderr)
        );
    }
    assert!(host.asked().is_empty());
    assert!(host.driven().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn with_no_server_on_this_machine_a_command_says_so() {
    let home = Home::new();
    let out = run(home.adroit(&["session", "list"]), "").await;
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no server runs on this machine"),
        "{}",
        text(&out.stderr)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paired_environment_is_linked_to_by_its_name() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let (served, address) = serve_remote(host.clone()).await;
    served.knows(&home.client());
    let config = home.config().join("adroit/cli");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("environments.toml"),
        format!(
            "[environments.work]\naddress = \"{address}\"\nserver = \"{}\"\n",
            served.server.identity().fingerprint()
        ),
    )
    .unwrap();

    let out = run(home.adroit(&["--env", "work", "terminal", "list"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "terminal list");

    let out = run(home.adroit(&["--env", "elsewhere", "terminal", "list"]), "").await;
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("adroit env pair"),
        "{}",
        text(&out.stderr)
    );

    let out = run(home.adroit(&["env", "list"]), "").await;
    assert!(
        text(&out.stdout).contains(&format!("work\t{address}")),
        "{}",
        text(&out.stdout)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_has_not_paired_this_client_refuses_it() {
    let home = Home::new();
    let (served, address) = serve_remote(FakeHost::new(Script::default())).await;
    let config = home.config().join("adroit/cli");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("environments.toml"),
        format!(
            "[environments.work]\naddress = \"{address}\"\nserver = \"{}\"\n",
            served.server.identity().fingerprint()
        ),
    )
    .unwrap();
    let out = run(home.adroit(&["--env", "work", "session", "list"]), "").await;
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("not paired"),
        "{}",
        text(&out.stderr)
    );
}

/// A session's delegation socket in `root` that tells each caller it is the
/// session `id`.
async fn delegation(root: &Path, id: adroit_model::SessionId) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let socket = adroit_cli_client::delegation::socket(root);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = tokio::net::UnixListener::bind(socket).unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = tokio::io::split(stream);
            let mut line = String::new();
            BufReader::new(read).read_line(&mut line).await.unwrap();
            let answer = serde_json::json!({"version": 1, "result": {"Ok": {"id": id}}});
            let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
        }
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_started_in_a_session_opens_beside_it() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    let root = home.dir.path().join("d");
    std::fs::create_dir_all(&root).unwrap();
    let id = adroit_model::SessionId::new();
    delegation(&root, id).await;

    let mut command = home.adroit(&["terminal", "start", "--program", "command", "--", "make"]);
    command
        .env("ADROIT_DELEGATION_TOKEN", "secret")
        .env("ADROIT_DELEGATION_ROOT", &root);
    let out = run(command, "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        host.ran()[0].0,
        args(&[
            "terminal",
            "start",
            "--opener",
            &id.to_string(),
            "--program",
            "command",
            "--",
            "make"
        ])
    );

    let mut command = home.adroit(&["session", "end", "api"]);
    command
        .env("ADROIT_DELEGATION_TOKEN", "secret")
        .env("ADROIT_DELEGATION_ROOT", &root);
    let out = run(command, "").await;
    assert_eq!(out.status.code(), Some(1));
    assert!(host.driven().is_empty(), "a session cannot end another");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_started_in_a_folder_of_this_machine_given_its_prompt_and_its_id_said() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    std::fs::create_dir_all(home.dir.path().join("api")).unwrap();

    let out = run(
        home.adroit(&[
            "session", "start", "--agent", "codex", "--dir", "api", "--model", "gpt-5.5", "--",
            "fix", "it",
        ]),
        "",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let driven = host.driven();
    let (session, start) = &driven[0];
    assert_eq!(&text(&out.stdout), session);
    let SessionRequest::Start {
        agent, dir, model, ..
    } = start
    else {
        panic!("driven {driven:?}");
    };
    assert_eq!(agent, "codex");
    assert_eq!(
        PathBuf::from(dir),
        std::fs::canonicalize(home.dir.path().join("api")).unwrap()
    );
    assert_eq!(model.as_deref(), Some("gpt-5.5"));
    assert!(
        matches!(&driven[1], (s, SessionRequest::Prompt { text, delivery: None, .. }) if s == session && text == "fix it"),
        "{driven:?}"
    );

    let out = run(home.adroit(&["session", "start", "--json"]), "look again\n").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let told: serde_json::Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(told["agent"], "claude", "claude unless another is named");
    assert!(
        matches!(&host.driven()[3].1, SessionRequest::Prompt { text, .. } if text == "look again"),
        "{:?}",
        host.driven()
    );

    let out = run(home.adroit(&["session", "start"]), " \n").await;
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr), "adroit: the prompt is empty");
}

#[tokio::test(flavor = "multi_thread")]
async fn another_machine_s_folder_is_named_in_full() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let (served, address) = serve_remote(host.clone()).await;
    served.knows(&home.client());
    let config = home.config().join("adroit/cli");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("environments.toml"),
        format!(
            "[environments.work]\naddress = \"{address}\"\nserver = \"{}\"\n",
            served.server.identity().fingerprint()
        ),
    )
    .unwrap();
    let start = |dir: Option<&'static str>| {
        let mut args = vec!["--env", "work", "session", "start", "--id", NEW_ID];
        args.extend(["--agent", "pi"]);
        if let Some(dir) = dir {
            args.extend(["--dir", dir]);
        }
        args.extend(["--", "go"]);
        home.adroit(&args)
    };

    for wrong in [Some("api"), None] {
        let out = run(start(wrong), "").await;
        assert_eq!(out.status.code(), Some(1));
        assert!(
            text(&out.stderr).contains("from its root"),
            "{}",
            text(&out.stderr)
        );
    }
    assert!(host.driven().is_empty());

    let out = run(start(Some("/srv/api")), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), NEW_ID);

    let scratch = home.adroit(&["--env", "work", "session", "start", "--scratch", "--", "go"]);
    let out = run(scratch, "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let (_, start) = host.driven().remove(2);
    assert!(
        matches!(&start, SessionRequest::Start { dir, scratch: true, .. } if dir.is_empty()),
        "{start:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_named_by_its_id_its_code_or_its_name() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    for word in ["s1", "k7f3", "api"] {
        let out = run(home.adroit(&["session", "interrupt", word]), "").await;
        assert!(out.status.success(), "{word}: {}", text(&out.stderr));
    }
    let out = run(home.adroit(&["session", "interrupt", "web"]), "").await;
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out.stderr), "adroit: no session is named web");
    let sessions: Vec<_> = host.driven().into_iter().map(|(id, _)| id).collect();
    assert_eq!(sessions, ["s1", "s1", "s1"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_or_an_answer_is_read_from_standard_input_when_not_given() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;

    let out = run(
        home.adroit(&["session", "send", "api", "--steer"]),
        "and the docs\n",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = run(
        home.adroit(&["session", "answer", "api", "a3", "text"]),
        "fix: it",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = run(home.adroit(&["session", "send", "api"]), "").await;
    assert_eq!(out.status.code(), Some(1));

    let driven: Vec<_> = host
        .driven()
        .into_iter()
        .map(|(_, request)| request)
        .collect();
    assert!(
        matches!(&driven[0], SessionRequest::Prompt { text, delivery: Some(Delivery::Steer), .. } if text == "and the docs"),
        "{driven:?}"
    );
    assert!(
        matches!(&driven[1], SessionRequest::Answer { ask, reply: Reply::Text { text }, .. } if ask == "a3" && text == "fix: it"),
        "{driven:?}"
    );
    assert_eq!(driven.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_session_logged_is_told_line_by_line_or_as_json_and_followed_when_asked() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;

    let out = run(
        home.adroit(&["session", "events", "api", "--from", "2"]),
        "",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "4\tagent: Reading the tests.\n5\tasks a1: Which branch? [0] main [1] dev\n6\tturn ended"
    );

    let out = run(home.adroit(&["session", "events", "s1", "--json"]), "").await;
    let lines: Vec<serde_json::Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 7);
    assert_eq!(lines[0]["op"], "event");
    assert_eq!(lines[0]["type"], "turn_started");
    assert_eq!(lines[6], serde_json::json!({"op": "caught_up", "last": 6}));

    let out = run(
        home.adroit(&["session", "events", "s1", "--from", "6", "--follow"]),
        "",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "6\tturn ended\n7\tturn started");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_shown_as_it_stands_with_what_its_last_turn_said() {
    let home = Home::new();
    let _served = serve_local(FakeHost::new(Script::default()), &home.server()).await;

    let out = run(home.adroit(&["session", "show", "api"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "s1\tk7f3\tcodex\twaiting\t6\t/work\tapi\n1\tturn started\n4\tagent: Reading the tests.\n5\tasks a1: Which branch? [0] main [1] dev\n6\tturn ended"
    );
    let out = run(home.adroit(&["session", "show", "api", "--json"]), "").await;
    let told: serde_json::Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(told["session"]["code"], "k7f3");
    assert_eq!(told["events"].as_array().unwrap().len(), 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_says_how_the_session_stands_and_exits_3_while_it_still_works() {
    fn working() -> Vec<SessionSummary> {
        vec![SessionSummary {
            working: true,
            waiting: false,
            ..support::listed_session()
        }]
    }
    let home = Home::new();
    let _served = serve_local(FakeHost::new(Script::default()), &home.server()).await;
    let out = run(home.adroit(&["session", "wait", "api", "--json"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text(&out.stdout)).unwrap(),
        serde_json::json!({"id": "s1", "stands": "waiting"})
    );

    let home = Home::new();
    let host = FakeHost::new(Script {
        sessions: working,
        hold: true,
        ..Script::default()
    });
    let _served = serve_local(host, &home.server()).await;
    let out = run(
        home.adroit(&["session", "wait", "api", "--timeout", "1"]),
        "",
    )
    .await;
    assert_eq!(out.status.code(), Some(3), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "working");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sessions_are_watched_one_json_line_each() {
    let home = Home::new();
    let _served = serve_local(FakeHost::new(Script::default()), &home.server()).await;
    let out = run(home.adroit(&["session", "watch", "--once"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let told: serde_json::Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(told["id"], "s1");

    let out = run(home.adroit(&["session", "watch"]), "").await;
    let lines: Vec<serde_json::Value> = text(&out.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[1]["waiting"], false);
    assert_eq!(lines[2], serde_json::json!({"id": "s1", "removed": true}));
    assert_eq!(out.status.code(), Some(1), "the fake ends the stream");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_ended_is_resumed_on_its_conversation() {
    fn ended() -> Vec<SessionSummary> {
        vec![SessionSummary {
            running: false,
            working: false,
            waiting: false,
            ..support::listed_session()
        }]
    }
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    let out = run(home.adroit(&["session", "resume", "api"]), "").await;
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("only a session that ended"));

    let home = Home::new();
    let host = FakeHost::new(Script {
        sessions: ended,
        ..Script::default()
    });
    let _served = serve_local(host.clone(), &home.server()).await;
    let out = run(
        home.adroit(&["session", "resume", "api", "--", "go", "on"]),
        "",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let driven = host.driven();
    assert!(
        matches!(&driven[0].1, SessionRequest::Start { agent, dir, resume: Some(c), .. } if agent == "codex" && dir == "/work" && c == "c-1"),
        "{driven:?}"
    );
    assert!(
        matches!(&driven[1].1, SessionRequest::Prompt { text, .. } if text == "go on"),
        "{driven:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_files_a_session_changed_are_listed() {
    fn edits() -> Vec<SessionEvent> {
        vec![SessionEvent {
            seq: 1,
            at: 0,
            kind: EventKind::ToolFinished {
                tool: "edit".into(),
                output: String::new(),
                failed: false,
                diffs: vec![FileDiff {
                    path: "src/lib.rs".into(),
                    patch: String::new(),
                    created: false,
                    deleted: false,
                }],
            },
        }]
    }
    let home = Home::new();
    let host = FakeHost::new(Script {
        log: edits,
        ..Script::default()
    });
    let _served = serve_local(host, &home.server()).await;
    let out = run(home.adroit(&["session", "changes", "api"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "src/lib.rs");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_command_that_opens_the_agent_s_tui_is_printed() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;

    let out = run(home.adroit(&["session", "tui", "api"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "cd /work && claude --resume c-1");

    let out = run(home.adroit(&["session", "tui", "s1", "--json"]), "").await;
    let told: serde_json::Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(
        told,
        serde_json::json!({"dir": "/work", "command": ["claude", "--resume", "c-1"]})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sessions_driven_are_listed_and_one_is_named_at_its_start() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;

    let out = run(home.adroit(&["session", "list"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "s1\tk7f3\tcodex\twaiting\t6\t/work\tapi");
    let out = run(home.adroit(&["session", "list", "--json"]), "").await;
    let listed: serde_json::Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(listed[0]["name"], "api");
    let out = run(home.adroit(&["session", "list", "--dir", "."]), "").await;
    assert_eq!(text(&out.stdout), "", "s1 works in /work");

    let out = run(
        home.adroit(&[
            "session",
            "start",
            "--agent",
            "claude",
            "--name",
            "api",
            "--permission-mode",
            "acceptEdits",
            "--",
            "go",
        ]),
        "",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let (_, request) = host.driven().remove(0);
    assert!(
        matches!(
            &request,
            SessionRequest::Start { name: Some(name), permission_mode: Some(mode), .. }
                if name == "api" && mode == "acceptEdits"
        ),
        "{request:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_that_ended_is_listed_only_when_asked() {
    fn ended() -> Vec<SessionSummary> {
        vec![SessionSummary {
            running: false,
            ..support::listed_session()
        }]
    }
    let home = Home::new();
    let _served = serve_local(
        FakeHost::new(Script {
            sessions: ended,
            ..Script::default()
        }),
        &home.server(),
    )
    .await;
    let out = run(home.adroit(&["session", "list"]), "").await;
    assert_eq!(text(&out.stdout), "");
    let out = run(home.adroit(&["session", "list", "--ended"]), "").await;
    assert!(
        text(&out.stdout).contains("\tstopped\t"),
        "{}",
        text(&out.stdout)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_started_under_a_profile_with_the_permissions_a_file_gives() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    std::fs::write(
        home.dir.path().join("p.json"),
        r#"{"agent":"claude","permission_mode":"plan","disallowed_tools":[]}"#,
    )
    .unwrap();
    let out = run(
        home.adroit(&[
            "session",
            "start",
            "--profile",
            "claude-work",
            "--permissions-file",
            "p.json",
            "--",
            "go",
        ]),
        "",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let (_, start) = host.driven().remove(0);
    assert!(
        matches!(
            &start,
            SessionRequest::Start { profile: Some(profile), permissions: Some(AgentPermissions::Custom(_)), .. }
                if profile == "claude-work"
        ),
        "{start:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_renamed_and_forgotten() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    let out = run(home.adroit(&["session", "rename", "api", "the api"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = run(home.adroit(&["session", "forget", "k7f3"]), "").await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let driven: Vec<_> = host
        .driven()
        .into_iter()
        .map(|(_, request)| request)
        .collect();
    assert!(
        matches!(&driven[0], SessionRequest::Rename { name, .. } if name == "the api"),
        "{driven:?}"
    );
    assert!(
        matches!(&driven[1], SessionRequest::Forget { .. }),
        "{driven:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn images_go_with_a_prompt_in_the_order_given() {
    let home = Home::new();
    let host = FakeHost::new(Script::default());
    let _served = serve_local(host.clone(), &home.server()).await;
    std::fs::write(home.dir.path().join("shot.png"), b"png bytes").unwrap();
    std::fs::write(home.dir.path().join("photo.JPG"), b"jpeg bytes").unwrap();
    std::fs::write(home.dir.path().join("notes.txt"), b"text").unwrap();

    let out = run(
        home.adroit(&[
            "session",
            "send",
            "api",
            "--image",
            "shot.png",
            "--image",
            "photo.JPG",
            "--",
            "look",
        ]),
        "",
    )
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let (_, prompt) = host.driven().remove(0);
    let SessionRequest::Prompt {
        text: said, images, ..
    } = prompt
    else {
        panic!("driven {prompt:?}");
    };
    assert_eq!(said, "look");
    let images: Vec<_> = images
        .into_iter()
        .map(|image| (image.mime, image.data))
        .collect();
    assert_eq!(
        images,
        [
            ("image/png".to_string(), "cG5nIGJ5dGVz".to_string()),
            ("image/jpeg".to_string(), "anBlZyBieXRlcw==".to_string()),
        ]
    );

    let out = run(
        home.adroit(&[
            "session",
            "send",
            "api",
            "--image",
            "notes.txt",
            "--",
            "look",
        ]),
        "",
    )
    .await;
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("png, jpeg, gif or webp"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(host.driven().len(), 1);
}
