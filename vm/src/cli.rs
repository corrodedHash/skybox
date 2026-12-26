use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "skybox vm",
    bin_name = "skybox vm",
    version,
    about = "Disposable libvirt guests the OpenCode agent can ssh into"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Boot one disposable guest and give the agent `ssh vm-<id>`
    Up(UpArgs),
    /// Stop and destroy one guest, or every guest with --all
    Down(DownArgs),
    /// List recorded guests and their libvirt state
    List(ListArgs),
}

#[derive(Debug, Args)]
pub struct UpArgs {
    /// Run id, [A-Za-z0-9-] (default: <date>-<random>)
    #[arg(long)]
    pub id: Option<String>,

    /// Host ssh forward (default: first free port from VM_SSH_PORT)
    #[arg(long)]
    pub port: Option<u16>,

    /// Guest memory, e.g. 4G
    #[arg(long, env = "VM_MEM", default_value = "4G")]
    pub mem: String,

    /// Guest vcpus
    #[arg(long, env = "VM_VCPUS", default_value = "4")]
    pub cpus: String,

    /// Overlay size
    #[arg(long, env = "VM_DISK", default_value = "40G")]
    pub disk: String,

    /// Boot timeout in seconds
    #[arg(long, env = "VM_BOOT_TIMEOUT", default_value_t = 300)]
    pub timeout: u64,

    /// Print the commands instead of running them
    #[arg(long)]
    pub dry_run: bool,

    /// Show every stage with timing and detailed output instead of collapsed phases
    #[arg(long, short = 'v')]
    pub verbose: bool,
}

#[derive(Debug, Args)]
pub struct DownArgs {
    /// Run id (default: the only run, if there is exactly one)
    pub id: Option<String>,

    /// Stop every recorded or discovered guest
    #[arg(long, conflicts_with = "id")]
    pub all: bool,

    /// Keep the run directory and the human's copy of the key
    #[arg(long)]
    pub keep: bool,

    /// Do not try a clean poweroff first
    #[arg(long)]
    pub force: bool,

    /// Print the commands instead of running them
    #[arg(long)]
    pub dry_run: bool,

    /// Show every stage with timing and detailed output instead of collapsed phases
    #[arg(long, short = 'v')]
    pub verbose: bool,
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Print machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbose_flag_is_accepted_on_up_and_down_with_short_alias() {
        for args in [
            vec!["skybox vm", "up", "--verbose"],
            vec!["skybox vm", "up", "-v"],
            vec!["skybox vm", "down", "--verbose"],
            vec!["skybox vm", "down", "-v"],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            match cli.command {
                Command::Up(up) => assert!(up.verbose),
                Command::Down(down) => assert!(down.verbose),
                Command::List(_) => panic!("unexpected list"),
            }
        }
        let cli = Cli::try_parse_from(["skybox vm", "up"]).unwrap();
        match cli.command {
            Command::Up(up) => assert!(!up.verbose),
            _ => panic!("unexpected command"),
        }
    }
}
