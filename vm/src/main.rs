#[macro_use]
mod ui;
mod access;
mod cli;
mod config;
mod down;
mod exec;
mod libvirt;
mod list;
mod ssh;
mod state;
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
    let (verbose, dry_run_arg) = match &cli.command {
        Command::Up(args) => (args.verbose, args.dry_run),
        Command::Down(args) => (args.verbose, args.dry_run),
        Command::List(_) => (false, false),
    };
    ui::configure(verbose, cfg.dry_run || dry_run_arg);

    let result = match cli.command {
        Command::Up(args) => up::run(cfg, args),
        Command::Down(args) => down::run(cfg, args),
        Command::List(args) => list::run(cfg, args),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            ui::error(format_args!("{error:#}"));
            ExitCode::FAILURE
        }
    }
}
