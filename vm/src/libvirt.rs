use std::process::{Command, Output};

use anyhow::Result;

use crate::config::Config;
use crate::exec::{capture_output, capture_stdout, elevated, run, status_ok};

pub fn virsh_cmd(cfg: &Config, args: &[&str]) -> Command {
    let mut cmd = elevated(cfg, "virsh");
    cmd.args(["-c", &cfg.libvirt_uri]).args(args);
    // skybox vm down matches libvirt's "no such domain" message, so its wording must
    // not depend on the caller's locale.
    cmd.env("LC_ALL", "C");
    cmd
}

pub fn virsh_run(cfg: &Config, args: &[&str]) -> Result<()> {
    let mut cmd = virsh_cmd(cfg, args);
    run(cfg, &mut cmd)
}

pub fn virsh_ok(cfg: &Config, args: &[&str]) -> bool {
    status_ok(virsh_cmd(cfg, args))
}

pub fn virsh_output(cfg: &Config, args: &[&str]) -> Result<Output> {
    capture_output(virsh_cmd(cfg, args))
}

pub fn virsh_text(cfg: &Config, args: &[&str]) -> Result<String> {
    capture_stdout(virsh_cmd(cfg, args))
}

pub fn libvirt_socket_active() -> bool {
    ["libvirtd.socket", "virtqemud.socket"]
        .iter()
        .any(|unit| unit_state(unit, "is-enabled") || unit_state(unit, "is-active"))
}

fn unit_state(unit: &str, verb: &str) -> bool {
    let mut cmd = Command::new("systemctl");
    cmd.args([verb, "--quiet", unit]);
    status_ok(cmd)
}
