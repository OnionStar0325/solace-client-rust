//! `browse` / `consume`: stream queue messages to stdout.

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{bounded, RecvTimeoutError};
use solace_core::ExcludeFilter;
use solace_engine::pipeline::{FlowSettings, FlowStats, Processor};
use solace_engine::FlowKind;

use crate::args::FlowArgs;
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

pub fn run(env: &Env, args: FlowArgs, kind: FlowKind) -> Result<ExitCode> {
    let info = env.profile(args.target.alias.as_deref())?;
    let queue = args.queue.clone().unwrap_or_else(|| info.queue_name.clone());
    anyhow::ensure!(!queue.is_empty(), "QueueName is not defined (use --queue)");

    let filter = if args.no_exclude {
        ExcludeFilter::default()
    } else {
        ExcludeFilter::new(info.exclude_patterns())?
    };
    let processor = Processor { filter };
    let settings = FlowSettings::default();
    settings.exclude.store(!args.no_exclude, Ordering::Relaxed);
    settings.format_json.store(!args.raw, Ordering::Relaxed);
    let stats = FlowStats::default();

    let conn = env.connect(&info)?;
    let (tx, rx) = bounded(1_024);
    let (err_tx, err_rx) = bounded::<String>(4);
    let flow = conn.open_flow(
        kind,
        &queue,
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
    eprintln!("{} {queue} on [{}] ...", kind.label(), info.display_name());

    let idle = args.idle_timeout.map(Duration::from_secs);
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut printed = 0u64;
    let mut last_activity = Instant::now();
    loop {
        if let Ok(why) = err_rx.try_recv() {
            anyhow::bail!("flow failed: {why}");
        }
        match rx.recv_timeout(POLL) {
            Ok(msg) => {
                last_activity = Instant::now();
                let record = processor.process(kind, &msg, &settings, &stats);
                if let Some(record) = &record {
                    print_record(&mut out, args.output, &msg, record)?;
                    out.flush()?;
                }
                // Consume: ack (remove) only what was printed or excluded on
                // purpose; messages still in the flow window stay on the queue.
                // Browse: keeps the browser window open (nothing is removed).
                if let Some(id) = msg.msg_id {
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
                if idle.is_some_and(|d| last_activity.elapsed() >= d) {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    out.flush()?;
    eprintln!(
        "{printed} printed, {} received, {} excluded",
        stats.received.load(Ordering::Relaxed),
        stats.excluded.load(Ordering::Relaxed)
    );
    Ok(ExitCode::SUCCESS)
}
