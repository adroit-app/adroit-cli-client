//! A session driven through its agent's protocol on its `session/<id>`
//! stream.

mod support;

use adroit_cli_client::session::driven::{
    Stands, Watched, follow, listed, request, waited, watched,
};
use adroit_cli_client::work::Unanswered;
use std::time::Duration;

use adroit_protocol::{
    EventKind, Reply, SessionEvent, SessionReply, SessionRequest, SessionSummary,
};
use support::{FakeHost, Script, linked, listed_session};

#[tokio::test]
async fn a_request_is_asked_on_the_session_s_own_stream_and_answered_by_its_id() {
    let host = FakeHost::new(Script::default());
    let link = linked(host.clone()).await;
    let reply = request(&link, "s1", |id| SessionRequest::Answer {
        id,
        ask: "a1".into(),
        reply: Reply::Chosen { indices: vec![1] },
    })
    .await
    .unwrap();
    let driven = host.driven();
    assert_eq!(driven.len(), 1);
    let (session, SessionRequest::Answer { id, ask, .. }) = &driven[0] else {
        panic!("driven {driven:?}");
    };
    assert_eq!((session.as_str(), ask.as_str()), ("s1", "a1"));
    assert_eq!(reply, SessionReply::Done { id: id.clone() });
}

#[tokio::test]
async fn each_request_goes_under_an_id_of_its_own() {
    let host = FakeHost::new(Script::default());
    let link = linked(host.clone()).await;
    for _ in 0..2 {
        request(&link, "s1", |id| SessionRequest::Interrupt { id })
            .await
            .unwrap();
    }
    let ids: Vec<_> = host
        .driven()
        .into_iter()
        .map(|(_, request)| match request {
            SessionRequest::Interrupt { id } => id,
            other => panic!("driven {other:?}"),
        })
        .collect();
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test]
async fn what_the_session_refuses_fails() {
    let link = linked(FakeHost::new(Script::default())).await;
    let refused = request(&link, "s1", |id| SessionRequest::Answer {
        id,
        ask: "gone".into(),
        reply: Reply::Allow { always: false },
    })
    .await
    .unwrap_err();
    assert_eq!(
        refused,
        Unanswered::Failed("no ask is open by that id".into())
    );
}

#[tokio::test]
async fn a_request_whose_answer_is_lost_is_unknown_and_not_asked_again() {
    let host = FakeHost::new(Script {
        hang_up: true,
        ..Script::default()
    });
    let link = linked(host.clone()).await;
    let lost = request(&link, "s1", |id| SessionRequest::Prompt {
        id,
        text: "fix it".into(),
        delivery: None,
        images: Vec::new(),
    })
    .await
    .unwrap_err();
    assert!(matches!(lost, Unanswered::Unknown(_)), "{lost:?}");
    assert_eq!(host.driven().len(), 1);
}

#[tokio::test]
async fn what_a_session_has_logged_is_told_from_the_number_asked_up_to_where_it_caught_up() {
    let host = FakeHost::new(Script::default());
    let link = linked(host.clone()).await;
    let mut told = Vec::new();
    follow(&link, "s1", 3, false, |reply| {
        told.push(reply.clone());
        true
    })
    .await
    .unwrap();
    let seqs: Vec<_> = told
        .iter()
        .filter_map(|reply| match reply {
            SessionReply::Event(event) => Some(event.seq),
            _ => None,
        })
        .collect();
    assert_eq!(seqs, vec![3, 4, 5, 6]);
    assert_eq!(told.last(), Some(&SessionReply::CaughtUp { last: 6 }));
    assert_eq!(
        host.driven(),
        vec![("s1".to_string(), SessionRequest::Subscribe { from: 3 })]
    );
}

#[tokio::test]
async fn a_followed_session_is_told_each_event_as_it_happens_after_catching_up() {
    let link = linked(FakeHost::new(Script::default())).await;
    let mut seqs = Vec::new();
    follow(&link, "s1", 6, true, |reply| {
        if let SessionReply::Event(event) = reply {
            seqs.push(event.seq);
        }
        true
    })
    .await
    .unwrap();
    assert_eq!(seqs, vec![6, 7]);
}

#[tokio::test]
async fn the_sessions_a_server_drives_are_listed() {
    let link = linked(FakeHost::new(Script::default())).await;
    assert_eq!(listed(&link).await.unwrap(), vec![listed_session()]);
}

fn working(last: u64) -> SessionSummary {
    SessionSummary {
        working: true,
        waiting: false,
        last,
        ..listed_session()
    }
}

#[tokio::test]
async fn a_wait_goes_on_from_the_last_event_listed_until_the_agent_asks() {
    let host = FakeHost::new(Script::default());
    let link = linked(host.clone()).await;
    let stood = waited(&link, &working(2), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(stood, Stands::Waiting);
    assert_eq!(
        host.driven(),
        vec![("s1".to_string(), SessionRequest::Subscribe { from: 3 })]
    );
}

#[tokio::test]
async fn a_wait_ends_with_the_turn() {
    fn no_ask() -> Vec<SessionEvent> {
        let mut log = support::a_turn();
        log.retain(|event| !matches!(event.kind, EventKind::Asked { .. }));
        log
    }
    let link = linked(FakeHost::new(Script {
        log: no_ask,
        ..Script::default()
    }))
    .await;
    let stood = waited(&link, &working(2), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(stood, Stands::Idle);
}

#[tokio::test]
async fn a_session_still_working_once_the_wait_is_over_is_told_so() {
    let link = linked(FakeHost::new(Script {
        hold: true,
        ..Script::default()
    }))
    .await;
    let stood = waited(&link, &working(6), Duration::from_millis(200))
        .await
        .unwrap();
    assert_eq!(stood, Stands::Working);
}

#[tokio::test]
async fn a_session_that_waits_or_ended_is_told_so_at_once() {
    let host = FakeHost::new(Script::default());
    let link = linked(host.clone()).await;
    let stood = waited(&link, &listed_session(), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(stood, Stands::Waiting);
    let ended = SessionSummary {
        running: false,
        ..listed_session()
    };
    let stood = waited(&link, &ended, Duration::from_secs(5)).await.unwrap();
    assert_eq!(stood, Stands::Stopped);
    assert!(host.driven().is_empty());
}

#[tokio::test]
async fn the_sessions_are_watched_as_listed_and_then_as_they_change() {
    let link = linked(FakeHost::new(Script::default())).await;
    let mut seen = Vec::new();
    let ended = watched(&link, false, |watched| {
        seen.push(match watched {
            Watched::Stands(session) => format!("{} waiting {}", session.id, session.waiting),
            Watched::Removed(id) => format!("{id} removed"),
        });
        true
    })
    .await;
    assert_eq!(seen, ["s1 waiting true", "s1 waiting false", "s1 removed"]);
    assert!(ended.is_err(), "the server ended the stream");

    let mut seen = 0;
    watched(&link, true, |_| {
        seen += 1;
        true
    })
    .await
    .unwrap();
    assert_eq!(seen, 1);
}
