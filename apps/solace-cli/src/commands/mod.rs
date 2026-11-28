mod flow;
mod profiles;
mod queues;
mod request;
mod send;

use std::process::ExitCode;

use anyhow::Result;

use crate::args::{Cli, Command};
use crate::env::Env;

pub fn run(cli: Cli) -> Result<ExitCode> {
    let env = Env::load(&cli.global)?;
    match cli.command {
        Command::Send(a) => send::run(&env, a),
        Command::Request(a) => request::run(&env, a),
        Command::Browse(a) => flow::run(&env, a, solace_engine::FlowKind::Browse),
        Command::Consume(a) => {
            if !a.yes && !flow::confirm_consume()? {
                return Ok(ExitCode::FAILURE);
            }
            flow::run(&env, a.flow, solace_engine::FlowKind::Consume)
        }
        Command::Receive(a) => flow::receive(&env, a),
        Command::Queues(a) => queues::run(&env, a),
        Command::Profiles(a) => profiles::run(&env, a),
    }
}
