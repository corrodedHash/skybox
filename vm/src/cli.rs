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
    /// Boot one disposable guest and give the agent `ssh vm`
    Up(UpArgs),
    /// Stop and destroy a guest (default: the last one)
    Down(DownArgs),
}

#[derive(Debug, Args)]
pub struct UpArgs {
    /// Run id, [A-Za-z0-9-] (default: <date>-<random>)
    #[arg(long)]
    pub id: Option<String>,

    /// Host ssh forward
    #[arg(long, env = "VM_SSH_PORT", default_value_t = 4097)]
    pub port: u16,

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
}

#[derive(Debug, Args)]
pub struct DownArgs {
    /// Run id (default: the last run booted by `skybox vm up`)
    pub id: Option<String>,

    /// Keep the run directory and the human's copy of the key
    #[arg(long)]
    pub keep: bool,

    /// Do not try a clean poweroff first
    #[arg(long)]
    pub force: bool,

    /// Print the commands instead of running them
    #[arg(long)]
    pub dry_run: bool,
}
