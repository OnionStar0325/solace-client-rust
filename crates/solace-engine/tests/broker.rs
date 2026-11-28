//! Integration tests against a real broker. Skipped unless `SOLACE_IT_HOST`
//! is set. Variables:
//!
//! * `SOLACE_IT_HOST` (e.g. `tcp://127.0.0.1:55555`), `SOLACE_IT_VPN` (default `default`)
//! * `SOLACE_IT_USER` / `SOLACE_IT_PASSWORD` (default `admin` / `admin`)
//! * `SOLACE_IT_QUEUE` (default `IT/QUEUE`; must exist and be empty)
//! * `SOLCLIENT_LIB` – path of libsolclient
//!
//! ```text
//! SOLACE_IT_HOST=tcp://127.0.0.1:55555 SOLCLIENT_LIB=... cargo test -p solace-engine --test broker -- --test-threads=1
//! ```

use std::sync::Arc;
use std::time::{Duration, Instant};

use solace_core::ConnectionInfo;
use solace_engine::*;

fn info() -> Option<ConnectionInfo> {
    let host = std::env::var("SOLACE_IT_HOST").ok()?;
    let var = |k: &str, d: &str| std::env::var(k).unwrap_or_else(|_| d.to_string());
    Some(ConnectionInfo {
        alias: "it".into(),
        host_name: host,
        vpn_name: var("SOLACE_IT_VPN", "default"),
        user_name: var("SOLACE_IT_USER", "admin"),
        password: var("SOLACE_IT_PASSWORD", "admin"),
        queue_name: var("SOLACE_IT_QUEUE", "IT/QUEUE"),
        exclude_patterns: Some(vec!["\"SKIP\"".into()]),
        ..Default::default()
    })
}

fn spawn(info: &ConnectionInfo) -> SessionHandle {
    let connector = create_connector(BackendKind::Solclient, None);
    let h = SessionHandle::spawn(connector, info.clone(), Arc::new(|| {}));
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::State(ConnState::Connected)));
    h
}

/// Drain events until `stop` matches or `timeout` passes; returns all events seen.
fn collect(h: &SessionHandle, timeout: Duration, stop: impl Fn(&SessionEvent) -> bool) -> Vec<SessionEvent> {
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        for ev in h.drain(1000) {
            if let SessionEvent::State(ConnState::Failed(why)) = &ev {
                panic!("connect failed: {why}");
            }
            let hit = stop(&ev);
            seen.push(ev);
            if hit {
                return seen;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    seen
}

fn records(events: &[SessionEvent], kind: RecordKind) -> Vec<Arc<Record>> {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::Record { record, .. } if record.kind == kind => Some(record.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn send_browse_consume_roundtrip() {
    let Some(info) = info() else {
        eprintln!("SOLACE_IT_HOST not set; skipped");
        return;
    };
    let queue = info.queue_name.clone();
    let h = spawn(&info);

    for (i, body) in ["{\"n\":1}", "{\"SKIP\":true}", "한글 본문"].iter().enumerate() {
        let encoding = if i == 2 { PayloadEncoding::Binary } else { PayloadEncoding::SdtStream };
        let t = h.send(SendSpec {
            destination: Destination::queue(queue.clone()),
            payload: body.to_string(),
            encoding,
            persistent: true,
            reply: None,
        });
        let ev = collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::SendFinished { ticket, .. } if *ticket == t));
        assert!(ev.iter().any(|e| matches!(e, SessionEvent::SendFinished { ok: true, .. })), "send failed: {ev:?}");
    }

    // Browse is non-destructive and applies ExcludePatterns.
    h.start_flow(FlowKind::Browse, queue.clone());
    let ev = collect(&h, Duration::from_secs(5), |_| false);
    let browsed = records(&ev, RecordKind::Browsed);
    assert_eq!(browsed.len(), 2, "browsed: {browsed:?}");
    assert!(browsed.iter().any(|r| r.content == "한글 본문"));
    h.stop_flow(FlowKind::Browse);

    // Consume acks after processing; exclude is off by default for consume.
    h.start_flow(FlowKind::Consume, queue.clone());
    let ev = collect(&h, Duration::from_secs(5), |_| false);
    assert_eq!(records(&ev, RecordKind::Received).len(), 3);
    h.stop_flow(FlowKind::Consume);
    drop(h);

    // A fresh session must see an empty queue: everything was acked.
    let h = spawn(&info);
    h.start_flow(FlowKind::Browse, queue);
    let ev = collect(&h, Duration::from_secs(3), |_| false);
    assert!(records(&ev, RecordKind::Browsed).is_empty(), "queue not empty after consume");
}

/// Needs a replier subscribed to `SOLACE_IT_REQUEST_TOPIC` (e.g. `it/request/>`
/// subscription; the test publishes to `it/request/session`).
#[test]
fn request_reply_through_session_actor() {
    let (Some(info), Ok(topic)) = (info(), std::env::var("SOLACE_IT_REQUEST_TOPIC")) else {
        eprintln!("SOLACE_IT_HOST / SOLACE_IT_REQUEST_TOPIC not set; skipped");
        return;
    };
    let h = spawn(&info);
    let mut latencies = Vec::new();
    for i in 0..50 {
        let started = Instant::now();
        let t = h.request(RequestSpec {
            destination: Destination::topic(topic.clone()),
            payload: format!("{{\"i\":{i},\"text\":\"한글\"}}"),
            encoding: if i % 2 == 0 { PayloadEncoding::SdtStream } else { PayloadEncoding::Binary },
            timeout: Duration::from_secs(5),
        });
        let ev = collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::SendFinished { ticket, .. } if *ticket == t));
        latencies.push(started.elapsed());
        assert!(ev.iter().any(|e| matches!(e, SessionEvent::SendFinished { ok: true, .. })), "request {i} failed: {ev:?}");
        let replies = records(&ev, RecordKind::Reply);
        assert_eq!(replies.len(), 1);
        assert!(replies[0].content.contains(&format!("\\\"i\\\":{i}")), "reply {i}: {}", replies[0].content);
        assert!(replies[0].content.contains("한글"));
    }
    latencies.sort();
    eprintln!(
        "request/reply x50: p50 {:?}, p95 {:?}, max {:?}",
        latencies[25],
        latencies[47],
        latencies[49]
    );

    // Timeout path reports an error record and ok=false.
    let t = h.request(RequestSpec {
        destination: Destination::topic("it/nobody/listens"),
        payload: "x".into(),
        encoding: PayloadEncoding::SdtStream,
        timeout: Duration::from_millis(500),
    });
    let ev = collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::SendFinished { ticket, .. } if *ticket == t));
    assert!(ev.iter().any(|e| matches!(e, SessionEvent::SendFinished { ok: false, .. })));
    assert!(records(&ev, RecordKind::Error).iter().any(|r| r.content.contains("no reply")), "{ev:?}");
}

#[test]
fn browse_unknown_queue_fails() {
    let Some(info) = info() else {
        return;
    };
    let h = spawn(&info);
    h.start_flow(FlowKind::Browse, "IT/DOES/NOT/EXIST");
    let ev = collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::Flow { state: FlowState::Failed(_), .. }));
    assert!(ev.iter().any(|e| matches!(e, SessionEvent::Flow { state: FlowState::Failed(_), .. })), "{ev:?}");
}
