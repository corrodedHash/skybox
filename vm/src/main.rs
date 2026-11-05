#[macro_use]
mod ui;
mod cli;
mod config;
mod down;
mod exec;
mod libvirt;
mod ssh;
mod templates;
mod up;
mod values;

use std::process::ExitCode;

use clap::Parser;

use cli::{Cli, Command};
use config::Config;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let cfg = Config::from_env();

    let result = match cli.command {
        Command::Up(args) => up::run(cfg, args),
        Command::Down(args) => down::run(cfg, args),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("skybox vm: error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
