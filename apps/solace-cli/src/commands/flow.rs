//! `browse` / `consume` / `receive`: stream messages to stdout.

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError};
use solace_core::{CollectorConfig, ConnectionInfo, ExcludeFilter};
use solace_engine::collect::Collector;
use solace_engine::pipeline::{FlowSettings, FlowStats, Processor};
use solace_engine::{Connection, FlowHandle, FlowKind, InboundMessage, Subscription};

use crate::args::{FlowArgs, ReceiveArgs, StreamArgs};
use crate::env::Env;
use crate::output::print_record;

const POLL: Duration = Duration::from_millis(250);

pub fn confirm_consume() -> Result<bool> {
    eprint!("consume removes messages from the queue. Continue? [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().eq_ignore_ascii_case("y"))
}

/// Where messages come from.
enum Source {
    /// Queue flow (browse or consume); processed messages are reported back.
    Flow(Box<dyn FlowHandle>),
    /// Topic subscriptions (direct messages); kept alive until the end.
    Topics(#[allow(dead_code)] Vec<Subscription>),
}

/// `browse` / `consume` on a queue.
pub fn run(env: &Env, args: FlowArgs, kind: FlowKind) -> Result<ExitCode> {
    let info = env.profile(args.target.alias.as_deref())?;
    let queue = args.queue.clone().unwrap_or_else(|| info.queue_name.clone());
    anyhow::ensure!(!queue.is_empty(), "QueueName is not defined (use --queue)");
    let conn = env.connect(&info)?;
    let (tx, rx, errors) = channels();
    let source = open_queue(conn.as_ref(), kind, &queue, tx, errors.0)?;
    eprintln!("{} queue {queue} on [{}] ...", kind.label(), info.display_name());
    let collectors = open_collectors(env, &args.stream)?;
    stream(&info, &args.stream, kind, source, rx, errors.1, collectors)
}

/// Presets (`--collect NAME`) plus the ad-hoc collector (`--collect-pattern` + `--collect-to`).
fn open_collectors(env: &Env, args: &StreamArgs) -> Result<Vec<Collector>> {
    let mut specs = Vec::new();
    for name in &args.collect {
        let preset = env
            .config
            .collector(name)
            .with_context(|| format!("collector `{name}` is not defined in connectioninfo.json (Collectors)"))?;
        specs.push(preset.clone());
    }
    if let Some(output) = &args.collect_to {
        specs.push(CollectorConfig {
            name: "cli".into(),
            patterns: args.collect_pattern.clone(),
            output: output.clone(),
            table: args.collect_table.clone(),
            ..Default::default()
        });
    }
    let collectors = specs.iter().map(Collector::open).collect::<Result<Vec<_>>>()?;
    for c in &collectors {
        let i = c.info();
        eprintln!("collect `{}` -> {} ({})", i.name, i.output.display(), i.format.label());
    }
    Ok(collectors)
}

/// `receive`: consume a queue or subscribe to one or more topics.
pub fn receive(env: &Env, args: ReceiveArgs) -> Result<ExitCode> {
    let info = env.profile(args.target.alias.as_deref())?;
    let conn = env.connect(&info)?;
    let (tx, rx, errors) = channels();
    let (kind, source) = match (&args.queue, args.topic.is_empty()) {
        (Some(queue), true) => {
            if !args.yes && !confirm_consume()? {
                return Ok(ExitCode::FAILURE);
            }
            let source = open_queue(conn.as_ref(), FlowKind::Consume, queue, tx, errors.0)?;
            eprintln!("Receive (consume) queue {queue} on [{}] ...", info.display_name());
            (FlowKind::Consume, source)
        }
        (None, false) => {
            let mut subs = Vec::new();
            for topic in &args.topic {
                let tx = tx.clone();
                subs.push(conn.subscribe(
                    topic,
                    Arc::new(move |m| {
                        let _ = tx.send(m);
                    }),
                )?);
            }
            eprintln!("Receive topic(s) {} on [{}] ...", args.topic.join(", "), info.display_name());
            (FlowKind::Consume, Source::Topics(subs))
        }
        _ => anyhow::bail!("give either --queue or one or more --topic"),
    };
    let collectors = open_collectors(env, &args.stream)?;
    stream(&info, &args.stream, kind, source, rx, errors.1, collectors)
}

type Channels = (crossbeam_channel::Sender<InboundMessage>, Receiver<InboundMessage>, (crossbeam_channel::Sender<String>, Receiver<String>));

fn channels() -> Channels {
    let (tx, rx) = bounded(1_024);
    (tx, rx, bounded::<String>(4))
}

fn open_queue(
    conn: &dyn Connection,
    kind: FlowKind,
    queue: &str,
    tx: crossbeam_channel::Sender<InboundMessage>,
    err_tx: crossbeam_channel::Sender<String>,
) -> Result<Source> {
    let flow = conn.open_flow(
        kind,
        queue,
        Arc::new(move |m| {
            let _ = tx.send(m);
        }),
        Arc::new(move |n| {
            if let Err(why) = n {
                let _ = err_tx.try_send(why);
            }
        }),
    )?;
    flow.resume()?;
    Ok(Source::Flow(flow))
}

fn stream(
    info: &ConnectionInfo,
    args: &StreamArgs,
    kind: FlowKind,
    source: Source,
    rx: Receiver<InboundMessage>,
    errors: Receiver<String>,
    mut collectors: Vec<Collector>,
) -> Result<ExitCode> {
    let filter = if args.no_exclude { ExcludeFilter::default() } else { ExcludeFilter::new(info.exclude_patterns())? };
    let processor = Processor { filter };
    let settings = FlowSettings::default();
    settings.exclude.store(!args.no_exclude, Ordering::Relaxed);
    settings.format_json.store(!args.raw, Ordering::Relaxed);
    let stats = FlowStats::default();

    let idle = args.idle_timeout.map(Duration::from_secs);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut printed = 0u64;
    let mut last_activity = Instant::now();
    loop {
        if let Ok(why) = errors.try_recv() {
            anyhow::bail!("flow failed: {why}");
        }
        match rx.recv_timeout(POLL) {
            Ok(msg) => {
                last_activity = Instant::now();
                let record = processor.process(kind, &msg, &settings, &stats);
                if let Some(record) = &record {
                    // Collect before acking: a consumed message is stored first.
                    // Store what is printed: formatted unless --raw.
                    let body = solace_engine::collect::stored_body(&msg, record);
                    for c in &mut collectors {
                        c.offer(&msg, &body);
                    }
                    print_record(&mut out, args.output, &msg, record)?;
                    out.flush()?;
                }
                // Consume: ack (remove) only what was printed or excluded on
                // purpose; messages still in the flow window stay on the queue.
                // Browse: keeps the browser window open (nothing is removed).
                // Topics: direct messages need no acknowledgement.
                if let (Source::Flow(flow), Some(id)) = (&source, msg.msg_id) {
                    flow.processed(id)?;
                }
                if record.is_some() {
                    printed += 1;
                    if args.count.is_some_and(|n| printed >= n) {
                        break;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                out.flush()?;
                for c in &mut collectors {
                    c.flush();
                }
                if idle.is_some_and(|d| last_activity.elapsed() >= d) {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    out.flush()?;
    drop(source);
    eprintln!(
        "{printed} printed, {} received, {} excluded",
        stats.received.load(Ordering::Relaxed),
        stats.excluded.load(Ordering::Relaxed)
    );
    let mut failed = false;
    for mut c in collectors {
        c.flush();
        let s = c.info().stats.clone();
        let errors = s.errors.load(Ordering::Relaxed);
        eprintln!(
            "collect `{}`: {} matched, {} written, {errors} errors -> {}",
            c.info().name,
            s.matched.load(Ordering::Relaxed),
            s.written.load(Ordering::Relaxed),
            c.info().output.display()
        );
        if errors > 0 {
            failed = true;
            if let Some(e) = s.last_error.lock().ok().and_then(|g| g.clone()) {
                eprintln!("  last error: {e}");
            }
        }
    }
    if failed {
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}
