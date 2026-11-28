//! `request`: one request/reply exchange.

use std::io::Read;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context as _, Result};
use solace_engine::{Destination, PayloadEncoding, RequestSpec};

use crate::args::RequestArgs;
use crate::env::Env;

pub fn run(env: &Env, args: RequestArgs) -> Result<ExitCode> {
    let info = env.profile(args.target.alias.as_deref())?;
    let destination = match (args.topic, args.queue) {
        (Some(t), _) => Destination::topic(t),
        (None, Some(q)) => Destination::queue(q),
        (None, None) => {
            anyhow::ensure!(!info.queue_name.is_empty(), "give --topic or --queue");
            Destination::topic(info.queue_name.clone())
        }
    };
    let payload = match (args.message, args.file) {
        (Some(m), _) => m,
        (None, Some(f)) => std::fs::read_to_string(&f).with_context(|| format!("cannot read {}", f.display()))?,
        (None, None) => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
    };
    let timeout = Duration::from_millis(args.timeout.unwrap_or(env.config.request_timeout_ms));
    let conn = env.connect(&info)?;
    let reply = conn.request(&RequestSpec {
        destination,
        payload,
        encoding: if args.binary { PayloadEncoding::Binary } else { PayloadEncoding::SdtStream },
        timeout,
    })?;
    println!("{}", solace_core::content::format_json_or_keep(&reply.payload));
    Ok(ExitCode::SUCCESS)
}
