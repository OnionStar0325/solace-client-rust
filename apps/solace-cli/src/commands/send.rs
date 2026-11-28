//! `send`: render every message of a template file and send it, asking for
//! confirmation per message unless `--yes`.

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Result;
use solace_core::template::{self, RenderContext, TemplateFile};
use solace_engine::{Destination, PayloadEncoding, ReplySpec, SendOutcome, SendSpec};

use crate::args::SendArgs;
use crate::env::Env;

enum Answer {
    Send,
    Skip,
    All,
    Quit,
}

fn ask() -> Result<Answer> {
    eprint!("[Enter] send, [k] skip, [a] send all, [q] quit > ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line)? == 0 {
        return Ok(Answer::Quit);
    }
    Ok(match line.trim().to_ascii_lowercase().as_str() {
        "k" => Answer::Skip,
        "a" => Answer::All,
        "q" => Answer::Quit,
        _ => Answer::Send,
    })
}

pub fn run(env: &Env, args: SendArgs) -> Result<ExitCode> {
    let info = env.profile(args.target.alias.as_deref())?;
    let destination = match (&args.queue, &args.topic) {
        (_, Some(t)) => Destination::topic(t.clone()),
        (Some(q), None) => Destination::queue(q.clone()),
        (None, None) => {
            anyhow::ensure!(!info.queue_name.is_empty(), "QueueName is not defined");
            Destination::queue(info.queue_name.clone())
        }
    };
    let reply_to = match (&args.reply_topic, &args.reply_queue) {
        (Some(t), _) => Some(Destination::topic(t.clone())),
        (None, Some(q)) => Some(Destination::queue(q.clone())),
        (None, None) => args.listen_reply.then(|| Destination::queue(info.reply_queue_name.clone())),
    }
    .filter(|d| !d.name.is_empty());

    let template = TemplateFile::load(&args.file)?;
    eprintln!("{} message(s) loaded from {}", template.message.len(), args.file.display());

    let conn = if args.dry_run { None } else { Some(env.connect(&info)?) };
    let mut rng = rand::thread_rng();
    let mut send_all = args.yes;
    let mut failures = 0;

    for (i, raw) in template.message.iter().enumerate() {
        let ctx = RenderContext::new(&args.inputs, info.time_key_variable.as_deref());
        let content = template::render(raw, &ctx, &mut rng);
        let reply_note = reply_to.as_ref().map(|r| format!(" (reply-to {r})")).unwrap_or_default();
        println!("--- Prepared Message {}/{} -> {destination}{reply_note}", i + 1, template.message.len());
        println!("{content}");

        let Some(conn) = conn.as_ref() else { continue };
        if !send_all {
            match ask()? {
                Answer::Send => {}
                Answer::Skip => {
                    eprintln!("Skipped ...");
                    continue;
                }
                Answer::All => send_all = true,
                Answer::Quit => break,
            }
        }
        let spec = SendSpec {
            destination: destination.clone(),
            payload: content,
            encoding: if args.binary { PayloadEncoding::Binary } else { PayloadEncoding::SdtStream },
            persistent: !args.direct,
            reply: reply_to.clone().map(|destination| ReplySpec {
                destination,
                timeout: Duration::from_millis(env.config.reply_timeout_ms),
            }),
        };
        match conn.send(&spec) {
            Ok(SendOutcome::Sent) => println!("--- Done."),
            Ok(SendOutcome::Replied(m)) => println!("--- Reply:\n{}", solace_core::content::format_json_or_keep(&m.payload)),
            Ok(SendOutcome::NoReply) => {
                failures += 1;
                println!("--- No Reply");
            }
            Err(e) => {
                failures += 1;
                eprintln!("send failed: {e:#}");
            }
        }
    }
    Ok(if failures == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}
