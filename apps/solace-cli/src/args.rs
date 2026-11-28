//! Command-line definition.

use std::ffi::OsString;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(name = "solace-cli", version, about = "Solace PubSub+ command-line client", propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Args)]
pub struct GlobalArgs {
    /// Path of connectioninfo.json (default: ./, exe dir, user config dir).
    #[arg(long, short = 'c', global = true, env = "SOLACE_CONFIG")]
    pub config: Option<PathBuf>,
    /// Path of libsolclient (.dll/.so/.dylib).
    #[arg(long, global = true, env = "SOLCLIENT_LIB")]
    pub lib: Option<PathBuf>,
    /// Use the in-process mock broker instead of a real one.
    #[arg(long, global = true)]
    pub mock: bool,
    /// More log output on stderr (-v info, -vv debug).
    #[arg(long, short = 'v', global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,
}

#[derive(Debug, Args, Clone)]
pub struct Target {
    /// Connection alias from connectioninfo.json (default: first profile).
    #[arg(long, short = 'a')]
    pub alias: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Send messages of a template file (`{"Message": [...]}`).
    Send(SendArgs),
    /// Request/reply: send one message and print the reply.
    Request(RequestArgs),
    /// Browse a queue without removing messages.
    Browse(FlowArgs),
    /// Consume (remove) messages from a queue.
    Consume(ConsumeArgs),
    /// List queues of the VPN through SEMP v2.
    Queues(QueuesArgs),
    /// List connection profiles.
    Profiles(ProfilesArgs),
}

#[derive(Debug, Args)]
pub struct SendArgs {
    #[command(flatten)]
    pub target: Target,
    /// Message template file.
    #[arg(long, short = 'f')]
    pub file: PathBuf,
    /// Values for ${1}, ${2}, ...
    pub inputs: Vec<String>,
    /// Destination queue (default: profile QueueName).
    #[arg(long, conflicts_with = "topic")]
    pub queue: Option<String>,
    /// Destination topic.
    #[arg(long)]
    pub topic: Option<String>,
    /// Wait for a reply on this queue (default: profile ReplyQueueName with --listen-reply).
    #[arg(long)]
    pub reply_queue: Option<String>,
    /// Wait for a reply on the profile's ReplyQueueName.
    #[arg(long)]
    pub listen_reply: bool,
    /// Plain binary attachment instead of an SDT stream.
    #[arg(long)]
    pub binary: bool,
    /// Direct (non-persistent) delivery.
    #[arg(long)]
    pub direct: bool,
    /// Send without asking for each message.
    #[arg(long, short = 'y')]
    pub yes: bool,
    /// Print the rendered messages without connecting.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct RequestArgs {
    #[command(flatten)]
    pub target: Target,
    /// Request topic.
    #[arg(long, conflicts_with = "queue")]
    pub topic: Option<String>,
    /// Request queue.
    #[arg(long)]
    pub queue: Option<String>,
    /// Message text (default: stdin).
    #[arg(long, short = 'm', conflicts_with = "file")]
    pub message: Option<String>,
    /// Read the message from a file.
    #[arg(long, short = 'f')]
    pub file: Option<PathBuf>,
    /// Reply timeout in milliseconds (default: RequestTimeoutMs).
    #[arg(long)]
    pub timeout: Option<u64>,
    #[arg(long)]
    pub binary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// `[time] Message ID[id]` header followed by the body.
    Text,
    /// One JSON object per line.
    Jsonl,
}

#[derive(Debug, Args)]
pub struct FlowArgs {
    #[command(flatten)]
    pub target: Target,
    /// Queue name (default: profile QueueName).
    #[arg(long, short = 'q')]
    pub queue: Option<String>,
    /// Stop after N messages.
    #[arg(long, short = 'n')]
    pub count: Option<u64>,
    /// Stop when no message arrives for this many seconds.
    #[arg(long)]
    pub idle_timeout: Option<u64>,
    /// Do not apply ExcludePatterns.
    #[arg(long)]
    pub no_exclude: bool,
    /// Print bodies as received (no JSON pretty-print).
    #[arg(long)]
    pub raw: bool,
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    pub output: OutputFormat,
}

#[derive(Debug, Args)]
pub struct ConsumeArgs {
    #[command(flatten)]
    pub flow: FlowArgs,
    /// Confirm that consumed messages are removed from the queue.
    #[arg(long, short = 'y')]
    pub yes: bool,
}

#[derive(Debug, Args)]
pub struct QueuesArgs {
    #[command(flatten)]
    pub target: Target,
    /// Case-insensitive substring filter.
    #[arg(long)]
    pub filter: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ProfilesArgs {
    #[arg(long)]
    pub json: bool,
}

const SUBCOMMANDS: &[&str] = &["send", "request", "browse", "consume", "queues", "profiles", "help"];

/// Keep the .NET CLI syntax working: `solace-cli -a ALIAS -f FILE in1 in2`
/// (no sub-command) is treated as `solace-cli send -a ALIAS -f FILE in1 in2`.
pub fn rewrite_legacy(mut argv: Vec<OsString>) -> Vec<OsString> {
    let words: Vec<String> = argv.iter().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let has_subcommand = words.iter().any(|w| SUBCOMMANDS.contains(&w.as_str()));
    let has_file = words.iter().any(|w| w == "-f" || w == "--file" || w.starts_with("--file="));
    if !has_subcommand && has_file && !argv.is_empty() {
        argv.insert(1, OsString::from("send"));
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn legacy_syntax_maps_to_send() {
        let argv = rewrite_legacy(os(&["x", "-a", "Default", "-f", "t.json", "A"]));
        let cli = Cli::try_parse_from(argv).unwrap();
        match cli.command {
            Command::Send(s) => {
                assert_eq!(s.target.alias.as_deref(), Some("Default"));
                assert_eq!(s.inputs, vec!["A"]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn explicit_subcommand_untouched() {
        let argv = rewrite_legacy(os(&["x", "browse", "-q", "Q", "--mock"]));
        assert!(matches!(Cli::try_parse_from(argv).unwrap().command, Command::Browse(_)));
    }
}
