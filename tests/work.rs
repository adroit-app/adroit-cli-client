//! A command run by the work host behind a link, plainly or by an ID.

mod support;

use adroit_cli_client::work::{OUTCOME_UNKNOWN, Unanswered, ran};
use adroit_protocol::{Ask, Request};
use support::{FakeHost, Script, linked};

fn args(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[tokio::test]
async fn a_command_is_run_by_the_work_host_on_the_control_stream() {
    let host = FakeHost::new(Script::default());
    let link = linked(host.clone()).await;
    let done = ran(
        &link,
        args(&["session", "list"]),
        "/work".into(),
        Some("in".into()),
        None,
        false,
    )
    .await
    .unwrap();
    assert_eq!(done.stdout, "session list");
    assert_eq!(
        host.asked(),
        vec![Ask::Run {
            args: args(&["session", "list"]),
            cwd: "/work".into(),
            input: Some("in".into()),
        }]
    );
}

#[tokio::test]
async fn a_change_goes_under_an_id_where_the_host_keeps_changes_by_one() {
    let host = FakeHost::new(Script {
        stamps: true,
        ..Script::default()
    });
    let link = linked(host.clone()).await;
    let done = ran(
        &link,
        args(&["session", "send", "s"]),
        "/".into(),
        None,
        None,
        false,
    )
    .await
    .unwrap();
    assert_eq!(done.stdout, "session send s");
    let asked = host.asked();
    assert_eq!(asked.len(), 1);
    let Ask::Apply { stamp, request } = &asked[0] else {
        panic!("asked {asked:?}");
    };
    assert_eq!((stamp.epoch, stamp.work.as_str()), (7, "work-1"));
    assert_eq!(stamp.id.len(), 32);
    assert!(matches!(**request, Request::Ask { .. }));
}

#[tokio::test]
async fn each_change_goes_under_an_id_of_its_own() {
    let host = FakeHost::new(Script {
        stamps: true,
        ..Script::default()
    });
    let link = linked(host.clone()).await;
    for _ in 0..2 {
        ran(
            &link,
            args(&["session", "end", "s"]),
            "/".into(),
            None,
            None,
            false,
        )
        .await
        .unwrap();
    }
    let ids: Vec<_> = host
        .asked()
        .into_iter()
        .filter_map(|ask| match ask {
            Ask::Apply { stamp, .. } => Some(stamp.id),
            _ => None,
        })
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test]
async fn a_read_is_asked_plainly_even_where_changes_go_under_an_id() {
    let host = FakeHost::new(Script {
        stamps: true,
        ..Script::default()
    });
    let link = linked(host.clone()).await;
    ran(
        &link,
        args(&["terminal", "list"]),
        "/".into(),
        None,
        None,
        false,
    )
    .await
    .unwrap();
    assert!(matches!(host.asked()[0], Ask::Run { .. }));
}

#[tokio::test]
async fn a_read_refused_without_an_id_is_asked_again_by_one() {
    let host = FakeHost::new(Script {
        stamps: true,
        refuse_plain: true,
        ..Script::default()
    });
    let link = linked(host.clone()).await;
    let done = ran(
        &link,
        args(&["session", "list"]),
        "/".into(),
        None,
        None,
        false,
    )
    .await
    .unwrap();
    assert_eq!(done.stdout, "session list");
    let asked = host.asked();
    assert!(matches!(asked[0], Ask::Run { .. }), "{asked:?}");
    assert!(matches!(asked[1], Ask::Apply { .. }), "{asked:?}");
}

#[tokio::test]
async fn a_change_whose_answer_is_lost_is_unknown_and_not_asked_again() {
    let host = FakeHost::new(Script {
        hang_up: true,
        ..Script::default()
    });
    let link = linked(host.clone()).await;
    let lost = ran(
        &link,
        args(&["session", "end", "s"]),
        "/".into(),
        None,
        None,
        false,
    )
    .await
    .unwrap_err();
    assert!(matches!(lost, Unanswered::Unknown(_)), "{lost:?}");
    assert_eq!(lost.code(), OUTCOME_UNKNOWN);
    assert_eq!(host.asked().len(), 1);
}

#[tokio::test]
async fn a_read_whose_answer_is_lost_failed() {
    let host = FakeHost::new(Script {
        hang_up: true,
        ..Script::default()
    });
    let link = linked(host.clone()).await;
    let lost = ran(
        &link,
        args(&["session", "list"]),
        "/".into(),
        None,
        None,
        false,
    )
    .await
    .unwrap_err();
    assert!(matches!(lost, Unanswered::Failed(_)), "{lost:?}");
    assert_eq!(lost.code(), 1);
}
