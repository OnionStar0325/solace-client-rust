//! `profiles`: list connection profiles (passwords are never printed).

use std::process::ExitCode;

use anyhow::Result;

use crate::args::ProfilesArgs;
use crate::env::Env;

pub fn run(env: &Env, args: ProfilesArgs) -> Result<ExitCode> {
    if args.json {
        let rows: Vec<_> = env
            .config
            .connections
            .iter()
            .map(|c| {
                serde_json::json!({
                    "alias": c.alias, "host": c.host_name, "vpn": c.vpn_name, "user": c.user_name,
                    "queue": c.queue_name, "replyQueue": c.reply_queue_name, "semp": c.semp_host_name,
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(ExitCode::SUCCESS);
    }
    println!("{:<16} {:<28} {:<12} {:<12} QUEUE", "ALIAS", "HOST", "VPN", "USER");
    for c in &env.config.connections {
        println!("{:<16} {:<28} {:<12} {:<12} {}", c.alias, c.host_name, c.vpn_name, c.user_name, c.queue_name);
    }
    Ok(ExitCode::SUCCESS)
}
