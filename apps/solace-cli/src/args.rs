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
    /// libsolclient file (.dll/.so/.dylib) or the folder that contains it.
    #[arg(long, global = true, env = "SOLCLIENT_LIB")]
    pub lib: Option<PathBuf>,
    /// Use the in-process mock broker instead of a real one.
    #[arg(long, global = true)]
    pub mock: bool,
    /// More log output on stderr (-v info, -vv debug).
    #[arg(long, short = 'v', global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,
    #[command(flatten)]
    pub conn: ConnArgs,
}

/// Connection details on the command line. Each one overrides the selected
/// profile; with `--host` and no connectioninfo.json a profile is built from
/// these options alone.
#[derive(Debug, Args, Default, Clone)]
pub struct ConnArgs {
    /// Broker host, e.g. tcp://host:55555 (overrides the profile's HostName).
    #[arg(long, global = true, env = "SOLACE_HOST")]
    pub host: Option<String>,
    /// Message VPN (overrides VPNName; default `default` without a profile).
    #[arg(long, global = true, env = "SOLACE_VPN")]
    pub vpn: Option<String>,
    /// Client username (overrides UserName).
    #[arg(long, short = 'u', global = true, env = "SOLACE_USER")]
    pub user: Option<String>,
    /// Password (overrides Password). Prefer SOLACE_PASSWORD or
    /// --password-stdin: command-line arguments are visible to other users.
    #[arg(long, global = true, env = "SOLACE_PASSWORD", hide_env_values = true, conflicts_with = "password_stdin")]
    pub password: Option<String>,
    /// Read the password from the first line of stdin.
    #[arg(long, global = true)]
    pub password_stdin: bool,
    /// SEMP v2 base URL, e.g. http://host:8080 (overrides SEMPHostName).
    #[arg(long, global = true, env = "SOLACE_SEMP_HOST")]
    pub semp_host: Option<String>,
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
    /// Request/reply: send one message (variables are filled in) and print the reply.
    Request(RequestArgs),
    /// Browse a queue without removing messages.
    Browse(FlowArgs),
    /// Consume (remove) messages from a queue.
    Consume(ConsumeArgs),
    /// Receive from a queue (consume) or from topic subscriptions (wildcards `*`, `>`).
    Receive(ReceiveArgs),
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
    #[arg(long, short = 'q', conflicts_with = "topic")]
    pub queue: Option<String>,
    /// Destination topic.
    #[arg(long, short = 't')]
    pub topic: Option<String>,
    /// Set reply-to to this queue and wait for the reply on it.
    #[arg(long, conflicts_with = "reply_topic")]
    pub reply_queue: Option<String>,
    /// Set reply-to to this topic and wait for the reply through a temporary subscription.
    #[arg(long)]
    pub reply_topic: Option<String>,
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
    /// Values for ${1}, ${2}, ...
    pub inputs: Vec<String>,
    /// Request topic.
    #[arg(long, short = 't', conflicts_with = "queue")]
    pub topic: Option<String>,
    /// Request queue.
    #[arg(long, short = 'q')]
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
    /// Queue name (default: profile QueueName). Topics cannot be browsed; use `receive --topic`.
    #[arg(long, short = 'q')]
    pub queue: Option<String>,
    #[command(flatten)]
    pub stream: StreamArgs,
}

#[derive(Debug, Args)]
pub struct ReceiveArgs {
    #[command(flatten)]
    pub target: Target,
    /// Consume (remove) messages from this queue.
    #[arg(long, short = 'q', conflicts_with = "topic")]
    pub queue: Option<String>,
    /// Subscribe to this topic; repeat for several (wildcards `*`, `>`).
    #[arg(long, short = 't')]
    pub topic: Vec<String>,
    /// Confirm that consumed queue messages are removed.
    #[arg(long, short = 'y')]
    pub yes: bool,
    #[command(flatten)]
    pub stream: StreamArgs,
}

/// Output and stop conditions shared by browse / consume / receive.
#[derive(Debug, Args)]
pub struct StreamArgs {
    /// Store matching messages with this collector preset from connectioninfo.json (repeatable).
    #[arg(long, value_name = "NAME")]
    pub collect: Vec<String>,
    /// Ad-hoc collector: store messages whose body matches this regex (repeatable, any match).
    #[arg(long, value_name = "REGEX", requires = "collect_to")]
    pub collect_pattern: Vec<String>,
    /// Output of the ad-hoc collector: .jsonl (JSON Lines) or .db/.sqlite (SQLite); appended.
    #[arg(long, value_name = "PATH", requires = "collect_pattern")]
    pub collect_to: Option<String>,
    /// SQLite table of the ad-hoc collector (default `messages`).
    #[arg(long, value_name = "TABLE", requires = "collect_to")]
    pub collect_table: Option<String>,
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
    /// Case-insensitive name filter: substring, or with `*` (any characters)
    /// and `?` (one character) a match of the whole name, e.g. 'DEV/*'.
    #[arg(long)]
    pub filter: Option<String>,
    #[arg(long)]
    pub json: bool,
    /// Also count bound consumers / browsers of the listed queues (one SEMP
    /// request per queue; narrow the list with --filter on busy brokers).
    #[arg(long)]
    pub consumers: bool,
}

#[derive(Debug, Args)]
pub struct ProfilesArgs {
    #[arg(long)]
    pub json: bool,
}

const SUBCOMMANDS: &[&str] = &["send", "request", "browse", "consume", "receive", "queues", "profiles", "help"];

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
    fn receive_takes_queue_or_topics() {
        let cli = Cli::try_parse_from(os(&["x", "receive", "-t", "a/>", "--topic", "b/*", "-n", "3"])).unwrap();
        match cli.command {
            Command::Receive(r) => {
                assert_eq!(r.topic, vec!["a/>", "b/*"]);
                assert!(r.queue.is_none());
                assert_eq!(r.stream.count, Some(3));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(os(&["x", "receive", "-q", "Q", "-t", "a"])).is_err(), "queue and topic conflict");
    }

    #[test]
    fn send_destinations_and_reply_targets() {
        let cli = Cli::try_parse_from(os(&["x", "send", "-f", "t.json", "-t", "a/b", "--reply-topic", "r/1"])).unwrap();
        match cli.command {
            Command::Send(s) => {
                assert_eq!(s.topic.as_deref(), Some("a/b"));
                assert_eq!(s.reply_topic.as_deref(), Some("r/1"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(os(&["x", "send", "-f", "t", "-q", "Q", "-t", "T"])).is_err());
        assert!(Cli::try_parse_from(os(&["x", "send", "-f", "t", "--reply-queue", "R", "--reply-topic", "T"])).is_err());
    }

    #[test]
    fn request_takes_variable_values() {
        let cli = Cli::try_parse_from(os(&["x", "request", "-t", "a/b", "-m", "${1}-${2}", "A", "B"])).unwrap();
        match cli.command {
            Command::Request(r) => {
                assert_eq!(r.message.as_deref(), Some("${1}-${2}"));
                assert_eq!(r.inputs, vec!["A", "B"]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn connection_options_are_global() {
        let cli = Cli::try_parse_from(os(&[
            "x", "receive", "-t", "a/>", "--host", "tcp://h:55555", "--vpn", "v", "-u", "me", "--semp-host", "http://h:8080",
        ]))
        .unwrap();
        assert_eq!(cli.global.conn.host.as_deref(), Some("tcp://h:55555"));
        assert_eq!(cli.global.conn.vpn.as_deref(), Some("v"));
        assert_eq!(cli.global.conn.user.as_deref(), Some("me"));
        assert_eq!(cli.global.conn.semp_host.as_deref(), Some("http://h:8080"));
        assert!(Cli::try_parse_from(os(&["x", "profiles", "--password", "p", "--password-stdin"])).is_err());
    }

    #[test]
    fn collect_options() {
        let cli = Cli::try_parse_from(os(&[
            "x", "browse", "-q", "Q", "--collect", "orders", "--collect-pattern", "A", "--collect-pattern", "B", "--collect-to", "o.db",
        ]))
        .unwrap();
        match cli.command {
            Command::Browse(b) => {
                assert_eq!(b.stream.collect, vec!["orders"]);
                assert_eq!(b.stream.collect_pattern, vec!["A", "B"]);
                assert_eq!(b.stream.collect_to.as_deref(), Some("o.db"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(Cli::try_parse_from(os(&["x", "browse", "--collect-pattern", "A"])).is_err(), "pattern needs --collect-to");
        assert!(Cli::try_parse_from(os(&["x", "browse", "--collect-to", "o.db"])).is_err(), "--collect-to needs a pattern");
    }

    #[test]
    fn explicit_subcommand_untouched() {
        let argv = rewrite_legacy(os(&["x", "browse", "-q", "Q", "--mock"]));
        assert!(matches!(Cli::try_parse_from(argv).unwrap().command, Command::Browse(_)));
    }
}
