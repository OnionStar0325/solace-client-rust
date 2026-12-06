//! `queues`: list VPN queues via SEMP v2.

use std::process::ExitCode;

use anyhow::Result;

use crate::args::QueuesArgs;
use crate::env::Env;

pub fn run(env: &Env, args: QueuesArgs) -> Result<ExitCode> {
    let info = env.profile(args.target.alias.as_deref())?;
    let name_filter = solace_core::NameFilter::new(args.filter.as_deref().unwrap_or(""));
    let mut queues: Vec<_> = env
        .connector
        .list_queues(&info)?
        .into_iter()
        .filter(|q| name_filter.matches(&q.queue_name))
        .collect();
    if args.consumers {
        env.connector.count_consumers(&info, &mut queues)?;
    }

    if args.json {
        let rows: Vec<_> = queues
            .iter()
            .map(|q| {
                let mut row = serde_json::json!({
                    "queueName": q.queue_name,
                    "accessType": q.access_type,
                    "permission": q.permission,
                });
                if args.consumers {
                    row["consumers"] = serde_json::json!(q.consumers);
                    row["browsers"] = serde_json::json!(q.browsers);
                }
                row
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else {
        let width = queues.iter().map(|q| q.queue_name.chars().count()).max().unwrap_or(10).max(10);
        if args.consumers {
            // `?`: the flow count of that queue could not be read.
            let count = |v: Option<u32>| v.map_or_else(|| "?".to_string(), |n| n.to_string());
            println!("{:<width$}  {:<12}  {:<22}  {:>9}  {:>8}", "QUEUE", "ACCESS", "PERMISSION", "CONSUMERS", "BROWSERS");
            for q in &queues {
                println!(
                    "{:<width$}  {:<12}  {:<22}  {:>9}  {:>8}",
                    q.queue_name,
                    q.access_type,
                    q.permission,
                    count(q.consumers),
                    count(q.browsers)
                );
            }
        } else {
            println!("{:<width$}  {:<12}  PERMISSION", "QUEUE", "ACCESS");
            for q in &queues {
                println!("{:<width$}  {:<12}  {}", q.queue_name, q.access_type, q.permission);
            }
        }
        eprintln!("{} queue(s)", queues.len());
    }
    Ok(ExitCode::SUCCESS)
}
