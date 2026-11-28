//! `queues`: list VPN queues via SEMP v2.

use std::process::ExitCode;

use anyhow::Result;

use crate::args::QueuesArgs;
use crate::env::Env;

pub fn run(env: &Env, args: QueuesArgs) -> Result<ExitCode> {
    let info = env.profile(args.target.alias.as_deref())?;
    let needle = args.filter.as_deref().unwrap_or("").to_lowercase();
    let queues: Vec<_> = env
        .connector
        .list_queues(&info)?
        .into_iter()
        .filter(|q| q.queue_name.to_lowercase().contains(&needle))
        .collect();

    if args.json {
        let rows: Vec<_> = queues
            .iter()
            .map(|q| serde_json::json!({"queueName": q.queue_name, "accessType": q.access_type, "permission": q.permission}))
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        let width = queues.iter().map(|q| q.queue_name.chars().count()).max().unwrap_or(10).max(10);
        println!("{:<width$}  {:<12}  PERMISSION", "QUEUE", "ACCESS");
        for q in &queues {
            println!("{:<width$}  {:<12}  {}", q.queue_name, q.access_type, q.permission);
        }
        eprintln!("{} queue(s)", queues.len());
    }
    Ok(ExitCode::SUCCESS)
}
