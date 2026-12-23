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

fn publish(destination: Destination, body: String, reply: Option<ReplySpec>) -> Outgoing {
    Outgoing::Send(SendSpec { destination, payload: body, encoding: PayloadEncoding::SdtStream, persistent: true, reply })
}

/// Results of a batch: ok flag of every message that was sent.
fn batch_results(h: &SessionHandle, batch: &BatchHandle) -> Vec<bool> {
    let first = batch.first_ticket();
    let ev = collect(h, Duration::from_secs(60), |e| matches!(e, SessionEvent::BatchFinished { first_ticket } if *first_ticket == first));
    assert!(matches!(ev.last(), Some(SessionEvent::BatchFinished { .. })), "batch did not finish");
    ev.iter()
        .filter_map(|e| match e {
            SessionEvent::SendFinished { ok, .. } => Some(*ok),
            _ => None,
        })
        .collect()
}

/// A batch arrives complete and in order; a missing reply stops it and the
/// messages after it never reach the queue.
#[test]
fn batch_order_and_stop_at_missing_reply() {
    let Some(info) = info() else { return };
    let queue = Destination::queue(info.queue_name.clone());
    let h = spawn(&info);
    let consumed = |n: usize| {
        h.start_flow(FlowKind::Consume, info.queue_name.clone());
        let mut bodies = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        while bodies.len() < n && Instant::now() < deadline {
            let ev = collect(&h, Duration::from_millis(200), |_| false);
            bodies.extend(records(&ev, RecordKind::Received).iter().map(|r| r.content.clone()));
        }
        // Anything beyond the expected messages.
        let ev = collect(&h, Duration::from_secs(1), |_| false);
        bodies.extend(records(&ev, RecordKind::Received).iter().map(|r| r.content.clone()));
        h.stop_flow(FlowKind::Consume);
        bodies
    };

    let started = Instant::now();
    let messages: Vec<_> = (0..500).map(|i| publish(queue.clone(), format!("batch {i} 한글"), None)).collect();
    let batch = h.send_batch(messages.into_iter());
    assert_eq!(batch_results(&h, &batch), vec![true; 500]);
    eprintln!("batch of 500 sent in {:?}", started.elapsed());
    assert_eq!(consumed(500), (0..500).map(|i| format!("batch {i} 한글")).collect::<Vec<_>>());

    let nobody = ReplySpec { destination: Destination::topic(format!("it/reply/{}", uuid_like())), timeout: Duration::from_millis(500) };
    let messages = vec![
        publish(queue.clone(), "before".into(), None),
        publish(Destination::topic("it/nobody/listens"), "no reply".into(), Some(nobody)),
        publish(queue, "after".into(), None),
    ];
    let batch = h.send_batch(messages.into_iter());
    assert_eq!(batch_results(&h, &batch), [true, false]);
    assert_eq!(consumed(1), ["before"]);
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

/// Browse through the spool (real flow -> processor -> spool files): format
/// flag on/off, read-back equality, and segment eviction under a small budget.
#[test]
fn browse_spool_roundtrip_and_eviction() {
    use solace_engine::spool::{SpoolConfig, SpoolReader};

    let Some(info) = info() else {
        return;
    };
    let queue = info.queue_name.clone();
    let base = std::env::temp_dir().join(format!("it-spool-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    // 256 KB segments, 512 KB budget: 300 x ~16 KB forces evictions.
    let cfg = SessionConfig {
        spool: Some(SpoolConfig { base_dir: base.clone(), segment_bytes: 256 << 10, max_bytes: 512 << 10 }),
    };
    let connector = create_connector(BackendKind::Solclient, None);
    let h = SessionHandle::spawn_with(connector, info.clone(), Arc::new(|| {}), cfg);
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::State(ConnState::Connected)));

    const N: usize = 300;
    let body = |i: usize| format!("{{\"i\":{i},\"name\":\"상품-{i}\",\"pad\":\"{}\"}}", "x".repeat(16_000));
    let mut last = 0;
    for i in 0..N {
        last = h.send(SendSpec {
            destination: Destination::queue(queue.clone()),
            payload: body(i),
            encoding: PayloadEncoding::SdtStream,
            persistent: true,
            reply: None,
        });
    }
    let ev = collect(&h, Duration::from_secs(60), |e| matches!(e, SessionEvent::SendFinished { ticket, .. } if *ticket == last));
    assert!(ev.iter().any(|e| matches!(e, SessionEvent::SendFinished { ticket, ok: true } if *ticket == last)));

    for format_json in [true, false] {
        h.settings(FlowKind::Browse).format_json.store(format_json, std::sync::atomic::Ordering::Relaxed);
        h.start_flow(FlowKind::Browse, queue.clone());
        let started = Instant::now();
        let (mut files, mut rows, mut evicted) = (None, Vec::new(), None::<u32>);
        while rows.len() < N && started.elapsed() < Duration::from_secs(60) {
            for ev in h.drain(1000) {
                match ev {
                    SessionEvent::SpoolStarted { files: f } => files = Some(f),
                    SessionEvent::Spooled { rows: r } => rows.extend(r),
                    SessionEvent::SpoolEvicted { through_segment } => evicted = Some(through_segment),
                    SessionEvent::Record { target: LogTarget::Browse, record } => panic!("not spooled: {}", record.content),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let elapsed = started.elapsed();
        let files = files.expect("SpoolStarted");
        assert_eq!(rows.len(), N, "format_json={format_json}");
        let evicted = evicted.expect("small budget must evict segments");
        assert!(files.bytes_on_disk() <= (512 + 256) << 10, "disk {}", files.bytes_on_disk());

        let mut reader = SpoolReader::new(files.clone());
        let mut readable = 0;
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.entry.formatted(), format_json);
            assert_eq!(row.record.formatted, format_json);
            let expected = if format_json { solace_core::content::format_json_or_keep(&body(i)) } else { body(i) };
            assert_eq!(row.record.content, expected, "record {i}");
            if row.entry.segment > evicted {
                let back = reader.read(&row.entry).unwrap();
                assert_eq!(back.content, expected, "spool read-back {i}");
                assert_eq!(back.formatted, format_json);
                readable += 1;
            } else {
                assert!(reader.read(&row.entry).is_err(), "evicted segment {} still readable", row.entry.segment);
            }
        }
        eprintln!(
            "spool browse format_json={format_json}: {N} msgs in {elapsed:?}, evicted through segment {evicted},              {readable} readable, {} KB on disk",
            files.bytes_on_disk() >> 10
        );
        h.stop_flow(FlowKind::Browse);
        drop(reader);
    }

    // Clean the queue for the other tests.
    h.start_flow(FlowKind::Consume, queue.clone());
    let started = Instant::now();
    let mut consumed = 0;
    while consumed < N && started.elapsed() < Duration::from_secs(60) {
        consumed += records(&h.drain(1000), RecordKind::Received).len();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(consumed, N);
    h.stop_flow(FlowKind::Consume);
    drop(h);
    // Spool directories are removed once the session and readers are gone.
    let deadline = Instant::now() + Duration::from_secs(10);
    let leftover = || std::fs::read_dir(base.join("session")).map(|d| d.count()).unwrap_or(0);
    while leftover() > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(leftover(), 0, "spool runs left behind");
    let _ = std::fs::remove_dir_all(base);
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

/// Topic subscription with wildcards, unsubscribe on drop, and reply-to a
/// topic (needs the replier on `SOLACE_IT_REQUEST_TOPIC` for the last part).
#[test]
fn topic_subscribe_and_reply_topic() {
    let Some(info) = info() else {
        return;
    };
    let conn = create_connector(BackendKind::Solclient, None).connect(&info, Arc::new(|_| {})).unwrap();
    let run = uuid_like();
    let base = format!("it/sub/{run}");
    let (tx, rx) = crossbeam_channel::unbounded();
    let sub = conn
        .subscribe(&format!("{base}/>"), Arc::new(move |m: InboundMessage| tx.send(m).unwrap()))
        .unwrap();
    let send = |topic: String, payload: &str| {
        conn.send(&SendSpec {
            destination: Destination::topic(topic),
            payload: payload.into(),
            encoding: PayloadEncoding::SdtStream,
            persistent: false,
            reply: None,
        })
        .unwrap()
    };
    send(format!("{base}/a"), "one");
    send(format!("{base}/b/c"), "두번째");
    send(format!("it/other/{run}"), "not mine");
    let mut got = Vec::new();
    while let Ok(m) = rx.recv_timeout(Duration::from_secs(3)) {
        got.push((m.destination.unwrap().name, m.payload));
        if got.len() == 2 {
            break;
        }
    }
    assert_eq!(got, vec![(format!("{base}/a"), "one".to_string()), (format!("{base}/b/c"), "두번째".to_string())]);
    assert!(rx.recv_timeout(Duration::from_millis(500)).is_err(), "non-matching topic delivered");
    drop(sub);
    send(format!("{base}/a"), "after unsubscribe");
    assert!(rx.recv_timeout(Duration::from_secs(1)).is_err(), "message after unsubscribe");

    let Ok(request_topic) = std::env::var("SOLACE_IT_REQUEST_TOPIC") else {
        eprintln!("SOLACE_IT_REQUEST_TOPIC not set; reply-topic part skipped");
        return;
    };
    let started = Instant::now();
    let outcome = conn
        .send(&SendSpec {
            destination: Destination::topic(request_topic),
            payload: "{\"reply\":\"topic\"}".into(),
            encoding: PayloadEncoding::Binary,
            persistent: false,
            reply: Some(ReplySpec { destination: Destination::topic(format!("it/reply/{run}")), timeout: Duration::from_secs(5) }),
        })
        .unwrap();
    match outcome {
        SendOutcome::Replied(m) => {
            assert!(m.payload.contains("\\\"reply\\\":\\\"topic\\\""), "{}", m.payload);
            assert_eq!(m.destination.unwrap().name, format!("it/reply/{run}"));
            eprintln!("reply via topic in {:?}", started.elapsed());
        }
        other => panic!("expected a reply on the topic, got {other:?}"),
    }
}

fn uuid_like() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{}-{nanos}", std::process::id())
}

/// Collection filters on a real browse: queue (spooled) and topic, JSON Lines
/// and SQLite outputs, only matching messages stored, append across runs.
#[test]
fn browse_collectors_jsonl_and_sqlite() {
    use solace_core::CollectorConfig;
    use solace_engine::spool::SpoolConfig;

    let Some(info) = info() else {
        return;
    };
    let queue = info.queue_name.clone();
    let dir = std::env::temp_dir().join(format!("it-collect-{}", uuid_like()));
    let cfg = SessionConfig {
        spool: Some(SpoolConfig { base_dir: dir.join("spool"), segment_bytes: 1 << 20, max_bytes: 1 << 30 }),
    };
    let h = SessionHandle::spawn_with(create_connector(BackendKind::Solclient, None), info.clone(), Arc::new(|| {}), cfg);
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::State(ConnState::Connected)));

    let jsonl = dir.join("orders.jsonl");
    let db = dir.join("orders.db");
    let collectors = vec![
        CollectorConfig {
            name: "orders-json".into(),
            patterns: vec![r#""type":\s*"ORDER""#.into()],
            output: jsonl.display().to_string(),
            ..Default::default()
        },
        CollectorConfig {
            name: "orders-db".into(),
            patterns: vec![r#""type":\s*"ORDER""#.into(), "^URGENT".into()],
            output: db.display().to_string(),
            table: Some("orders".into()),
            ..Default::default()
        },
    ];
    h.set_collectors(collectors.clone());
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::CollectStarted { collectors } if collectors.len() == 2));

    // 200 messages: every 4th is an ORDER, every 10th starts with URGENT.
    let body = |i: usize| {
        if i.is_multiple_of(10) {
            format!("URGENT {i} 긴급")
        } else if i.is_multiple_of(4) {
            format!("{{\"type\": \"ORDER\", \"i\": {i}, \"name\": \"주문-{i}\"}}")
        } else {
            format!("{{\"type\": \"QUOTE\", \"i\": {i}}}")
        }
    };
    let mut last = 0;
    for i in 0..200 {
        last = h.send(SendSpec {
            destination: Destination::queue(queue.clone()),
            payload: body(i),
            encoding: PayloadEncoding::SdtStream,
            persistent: true,
            reply: None,
        });
    }
    collect(&h, Duration::from_secs(60), |e| matches!(e, SessionEvent::SendFinished { ticket, .. } if *ticket == last));
    let orders = (0..200).filter(|i| i % 10 != 0 && i % 4 == 0).count();
    let urgent = (0..200).filter(|i| i % 10 == 0).count();

    for run in 0..2 {
        h.start_flow(FlowKind::Browse, queue.clone());
        let started = Instant::now();
        let mut rows = 0;
        while rows < 200 && started.elapsed() < Duration::from_secs(60) {
            for ev in h.drain(1000) {
                if let SessionEvent::Spooled { rows: r } = ev {
                    rows += r.len();
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(rows, 200, "run {run}");
        h.stop_flow(FlowKind::Browse);
    }
    // Turning collectors off flushes and closes the files.
    h.set_collectors(Vec::new());
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::CollectStarted { collectors } if collectors.is_empty()));
    std::thread::sleep(Duration::from_millis(300));

    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&jsonl)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), orders * 2, "JSONL: ORDER messages, appended over 2 runs");
    assert!(lines.iter().all(|l| l["payload"].as_str().unwrap().contains("ORDER")));
    assert_eq!(lines[0]["destination"], format!("queue:{queue}"));
    assert_eq!(lines[0]["collector"], "orders-json");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM orders", [], |r| r.get(0)).unwrap();
    assert_eq!(n as usize, (orders + urgent) * 2, "SQLite: ORDER or URGENT, appended over 2 runs");
    let korean: i64 = conn.query_row("SELECT COUNT(*) FROM orders WHERE payload LIKE '%긴급%'", [], |r| r.get(0)).unwrap();
    assert_eq!(korean as usize, urgent * 2);
    eprintln!("collect queue: jsonl {} lines, sqlite {n} rows", lines.len());

    // Topic browse with a collector.
    let topic_out = dir.join("topic.jsonl");
    h.set_collectors(vec![CollectorConfig {
        name: "alerts".into(),
        patterns: vec!["ALERT".into()],
        output: topic_out.display().to_string(),
        ..Default::default()
    }]);
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::CollectStarted { collectors } if collectors.len() == 1));
    let base = format!("it/collect/{}", uuid_like());
    h.start_source(FlowKind::Browse, FlowSource::Topics(vec![format!("{base}/>")]));
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::Flow { state: FlowState::Running, .. }));
    for (i, text) in ["ALERT disk", "info", "ALERT cpu", "debug"].iter().enumerate() {
        last = h.send(SendSpec {
            destination: Destination::topic(format!("{base}/{i}")),
            payload: text.to_string(),
            encoding: PayloadEncoding::Binary,
            persistent: false,
            reply: None,
        });
    }
    collect(&h, Duration::from_secs(30), |e| matches!(e, SessionEvent::SendFinished { ticket, .. } if *ticket == last));
    std::thread::sleep(Duration::from_millis(1000));
    h.set_collectors(Vec::new());
    collect(&h, Duration::from_secs(10), |e| matches!(e, SessionEvent::CollectStarted { collectors } if collectors.is_empty()));
    std::thread::sleep(Duration::from_millis(300));
    let topic_lines = std::fs::read_to_string(&topic_out).unwrap();
    assert_eq!(topic_lines.lines().count(), 2, "{topic_lines}");
    assert!(topic_lines.contains(&format!("topic:{base}/0")));

    // Clean the queue for the other tests.
    h.stop_flow(FlowKind::Browse);
    h.start_flow(FlowKind::Consume, queue);
    let started = Instant::now();
    let mut consumed = 0;
    while consumed < 200 && started.elapsed() < Duration::from_secs(60) {
        consumed += records(&h.drain(1000), RecordKind::Received).len();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(consumed, 200);
    drop((conn, h));
    let _ = std::fs::remove_dir_all(dir);
}
