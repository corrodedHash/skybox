use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use tempfile::{Builder, TempDir};

use crate::access;
use crate::cli::UpArgs;
use crate::config::{getent_ok, validate_ssh_owner, Config};
use crate::exec::{
    create_dir_mode, elevated, elevated_as, elevated_exists, have, read_text, require_not_root,
    run as run_command, set_mode, warm_sudo, write_text,
};
use crate::libvirt::{libvirt_socket_active, virsh_ok, virsh_output, virsh_run, virsh_text};
use crate::ssh::{vm_ssh, vm_ssh_ok};
use crate::state::{self, RunRecord};
use crate::templates::{self, render};
use crate::ui::Stage;
use crate::values::{default_id, fail, now_iso, qemu_img_is_qcow2, to_mb, valid_id, verify_sha512};

pub struct Up {
    cfg: Config,
    id: String,
    name: String,
    alias: String,
    run_dir: PathBuf,
    key_dir: PathBuf,
    key: PathBuf,
    tmp: TempDir,
    requested_port: Option<u16>,
    port: u16,
    mem: String,
    vcpus: String,
    disk: String,
    boot_timeout: u64,
    mem_mb: u64,
    pubkey: String,
    boot_start: Option<Instant>,
    strict: bool,
}

impl Up {
    pub fn new(cfg: Config, args: UpArgs) -> Result<Self> {
        let mut cfg = cfg;
        cfg.dry_run |= args.dry_run;

        let id = args.id.unwrap_or_else(default_id);
        if !valid_id(&id) {
            bail!("bad --id '{id}': use [A-Za-z0-9-], at most 48 chars");
        }

        let mem_mb = to_mb(&args.mem)?;
        let name = cfg.domain_name(&id);
        let alias = state::alias_for(&id);
        let run_dir = cfg.run_dir(&id);
        let key_dir = cfg.key_dir(&id);
        let key = key_dir.join("id_ed25519");
        let port = args.port.unwrap_or(cfg.ssh_port);
        let tmp = Builder::new()
            .prefix("opencode-vm.")
            .tempdir()
            .context("create a temp directory")?;

        Ok(Self {
            cfg,
            id,
            name,
            alias,
            run_dir,
            key_dir,
            key,
            tmp,
            port,
            requested_port: args.port,
            mem: args.mem,
            vcpus: args.cpus,
            disk: args.disk,
            boot_timeout: args.timeout,
            mem_mb,
            pubkey: String::new(),
            boot_start: None,
            strict: true,
        })
    }

    fn banner(&self) {
        say!("run:    {}", self.id);
        say!("domain: {}", self.name);
        say!("alias:  {}", self.alias);
    }

    fn summary(&self) {
        say!("");
        if self.cfg.dry_run {
            say!("dry-run complete: nothing was changed");
        } else {
            say!("ready: {}", self.name);
        }
        say!("ssh:    ssh {}", self.alias);
        say!("latest: ssh vm");
        if !self.cfg.ssh_owner_self {
            say!(
                "owner:  sudo -u {} -H ssh {}",
                self.cfg.agent_user,
                self.alias
            );
        }
        say!("copy:   rsync -az -e ssh ./ {}:/srv/ws/", self.alias);
        say!("stop:   skybox vm down {}", self.id);
        say!("list:   skybox vm list");
    }
}

// --- stages ---------------------------------------------------------------

fn preflight(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();

    if !Path::new("/dev/kvm").exists() {
        fail(
            &cfg,
            "/dev/kvm is missing — load kvm_amd/kvm_intel and check that /dev/kvm is not hidden"
                .to_string(),
        )?;
    }

    for (program, hint) in [
        ("virsh", "install libvirt (provides virsh)"),
        (
            "qemu-system-x86_64",
            "install QEMU (provides qemu-system-x86_64)",
        ),
        ("qemu-img", "install QEMU (provides qemu-img)"),
        (
            "cloud-localds",
            "install cloud-image-utils (provides cloud-localds)",
        ),
        (
            "passt",
            "install passt (libvirt forwards ports only with the passt backend)",
        ),
        (
            "virt-xml-validate",
            "install libvirt (provides virt-xml-validate)",
        ),
        ("ssh", "install an SSH client (provides ssh)"),
        ("ssh-keygen", "install an SSH client (provides ssh-keygen)"),
        (
            "ssh-keyscan",
            "install an SSH client (provides ssh-keyscan)",
        ),
    ] {
        if !have(program) {
            fail(&cfg, format!("{program} not found — {hint}"))?;
        }
    }

    if !getent_ok(&["group", "kvm"]) {
        fail(&cfg, "group 'kvm' does not exist".to_string())?;
    }
    if !getent_ok(&["passwd", cfg.qemu_user.as_str()]) {
        fail(
            &cfg,
            format!(
                "libvirt's qemu user '{}' does not exist (is libvirt installed? override with VM_QEMU_USER)",
                cfg.qemu_user
            ),
        )?;
    }
    if !libvirt_socket_active() {
        fail(
            &cfg,
            "libvirt's socket is not enabled — sudo systemctl enable --now libvirtd.socket"
                .to_string(),
        )?;
    }

    let records = state::load_records(&cfg)?;
    if let Some(record) = records.iter().find(|record| record.id == up.id) {
        fail(
            &cfg,
            format!(
                "run {} is already recorded on port {} — pick another --id or skybox vm down {}",
                record.id, record.port, record.id
            ),
        )?;
    }
    if up.run_dir.exists() {
        fail(
            &cfg,
            format!(
                "{} already exists — pick another --id or skybox vm down {}",
                up.run_dir.display(),
                up.id
            ),
        )?;
    }
    if let Some(other) = records.iter().find(|record| record.alias == up.alias) {
        fail(
            &cfg,
            format!(
                "alias {} is already used by run {} — pick another --id",
                up.alias, other.id
            ),
        )?;
    }

    match state::allocate_port(&cfg, &records, up.requested_port) {
        Ok(port) => up.port = port,
        Err(error) => {
            fail(&cfg, format!("{error:#}"))?;
            up.port = up.requested_port.unwrap_or(cfg.ssh_port);
        }
    }
    detail!("ssh port {}", up.port);

    if !cfg.dry_run {
        // The first privileged calls: prove sudo and libvirt are both usable
        // before anything is written. Also warms the sudo timestamp for the
        // captured calls below.
        warm_sudo(&cfg)?;
        if !virsh_ok(&cfg, &["version"]) {
            bail!(
                "cannot talk to {} through sudo — is libvirtd.socket running? (sudo systemctl status libvirtd.socket)",
                cfg.libvirt_uri
            );
        }
    }

    let domain_exists = if cfg.dry_run {
        // /etc/libvirt/qemu is world-readable, so this needs no privilege.
        Path::new("/etc/libvirt/qemu")
            .join(format!("{}.xml", up.name))
            .exists()
    } else {
        virsh_ok(&cfg, &["dominfo", &up.name])
    };
    if domain_exists {
        let hint = if cfg.dry_run {
            format!(
                "domain {} is already defined — skybox vm down {} or sudo virsh undefine {}",
                up.name, up.id, up.name
            )
        } else {
            format!(
                "domain {} is already defined — skybox vm down {}",
                up.name, up.id
            )
        };
        fail(&cfg, hint)?;
    }

    Ok(())
}

fn reserve(up: &mut Up) -> Result<()> {
    if up.cfg.dry_run {
        detail!("would reserve run {} on ssh port {}", up.id, up.port);
        return Ok(());
    }

    let record = RunRecord::starting(&up.cfg, &up.id, up.port);
    state::save_record(&up.cfg, &record)?;
    detail!("recorded {}", up.cfg.record_path(&up.id).display());
    Ok(())
}

fn host_directories(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();
    let mut cmd = elevated(&cfg, "install");
    cmd.args(["-d", "-m", "0755", "-o", "root", "-g", "root"])
        .arg(&cfg.root)
        .arg(&cfg.images)
        .arg(&cfg.runs);
    run_command(&cfg, &mut cmd)
}

fn base_image(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();

    if cfg.base.exists() {
        detail!("using {}", cfg.base.display());
        if !cfg.dry_run {
            verify_sha512(&cfg.base, &cfg.base_sha512).map_err(|error| {
                anyhow!(
                    "{} does not match the pin; remove it and re-run ({error})",
                    cfg.base.display()
                )
            })?;
        }
        return Ok(());
    }

    detail!("downloading {}", cfg.base_url);
    detail!("({} MiB, sha512 pinned)", cfg.base_size_mib());
    let download = up.tmp.path().join("base.qcow2");
    let mut curl = Command::new("curl");
    curl.args([
        "-fL",
        "--retry",
        "3",
        "--connect-timeout",
        "15",
        "--progress-bar",
        "-o",
    ])
    .arg(&download)
    .arg(&cfg.base_url);
    run_command(&cfg, &mut curl)?;

    if cfg.dry_run {
        detail!("+ sha512sum {}", download.display());
        detail!("(compare with the pin)");
    } else {
        verify_sha512(&download, &cfg.base_sha512)
            .map_err(|error| anyhow!("sha512 mismatch: refusing to install ({error})"))?;
        if !qemu_img_is_qcow2(&download)? {
            bail!("download is not a qcow2 image");
        }
    }

    let mut install = elevated(&cfg, "install");
    install.args(["-m", "0644"]).arg(&download).arg(&cfg.base);
    run_command(&cfg, &mut install)
}

fn ssh_key(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();

    if cfg.dry_run {
        up.pubkey =
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDryRunDryRunDryRunDryRunDryRunDryRun0 dry-run@vm"
                .to_string();
        return Ok(());
    }

    create_dir_mode(&up.key_dir, 0o700)?;
    let pub_path = PathBuf::from(format!("{}.pub", up.key.display()));
    let _ = fs::remove_file(&up.key);
    let _ = fs::remove_file(&pub_path);

    let comment = format!("opencode-vm-{}", up.id);
    let mut keygen = Command::new("ssh-keygen");
    keygen
        .args(["-q", "-t", "ed25519", "-N", "", "-C", &comment, "-f"])
        .arg(&up.key);
    run_command(&cfg, &mut keygen)?;

    up.pubkey = read_text(&pub_path)?.trim().to_string();
    if up.pubkey.is_empty() {
        bail!("{} is empty", pub_path.display());
    }
    set_mode(&up.key, 0o600)?;
    set_mode(&pub_path, 0o600)?;
    Ok(())
}

fn cloud_init_seed(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();
    let user_data = render(
        templates::USER_DATA,
        &[("ID", up.id.as_str()), ("PUBKEY", up.pubkey.as_str())],
    );
    let meta_data = render(templates::META_DATA, &[("ID", up.id.as_str())]);

    let user_path = up.tmp.path().join("user-data");
    let meta_path = up.tmp.path().join("meta-data");
    let seed_path = up.tmp.path().join("seed.iso");
    write_text(&user_path, &user_data)?;
    write_text(&meta_path, &meta_data)?;

    let mut seed = Command::new("cloud-localds");
    seed.arg(&seed_path).arg(&user_path).arg(&meta_path);
    run_command(&cfg, &mut seed)
}

fn run_directory(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();

    let mut dir = elevated(&cfg, "install");
    dir.args([
        "-d",
        "-m",
        "0755",
        "-o",
        cfg.qemu_user.as_str(),
        "-g",
        cfg.qemu_user.as_str(),
    ])
    .arg(&up.run_dir);
    run_command(&cfg, &mut dir)?;

    let mut copy = elevated(&cfg, "install");
    copy.args(["-m", "0644"])
        .arg(up.tmp.path().join("seed.iso"))
        .arg(up.tmp.path().join("user-data"))
        .arg(&up.run_dir);
    run_command(&cfg, &mut copy)?;

    let overlay = up.run_dir.join("run.qcow2");
    let mut qemu = elevated_as(&cfg, cfg.qemu_user.as_str(), "qemu-img");
    qemu.args(["create", "-q", "-f", "qcow2", "-F", "qcow2", "-b"])
        .arg(&cfg.base)
        .arg(&overlay)
        .arg(&up.disk);
    run_command(&cfg, &mut qemu)?;

    let meta = format!(
        "id={}\ndomain={}\nalias={}\nssh_port={}\nmem={}\ncreated={}\n",
        up.id,
        up.name,
        up.alias,
        up.port,
        up.mem,
        now_iso()
    );
    let meta_path = up.tmp.path().join("meta.env");
    write_text(&meta_path, &meta)?;
    let mut install = elevated(&cfg, "install");
    install
        .args(["-m", "0644"])
        .arg(&meta_path)
        .arg(&up.run_dir);
    run_command(&cfg, &mut install)
}

fn domain_xml(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();
    let run_dir = up.run_dir.to_string_lossy().into_owned();
    let port = up.port.to_string();
    let memory = up.mem_mb.to_string();
    let soft = ((up.mem_mb + 1024) * 1024).to_string();
    let hard = ((up.mem_mb + 2048) * 1024).to_string();
    let rendered = render(
        templates::DOMAIN_XML,
        &[
            ("ID", up.id.as_str()),
            ("DOMAIN", up.name.as_str()),
            ("RUN_DIR", &run_dir),
            ("PORT", &port),
            ("MEM_MB", &memory),
            ("SOFT_KB", &soft),
            ("HARD_KB", &hard),
            ("VCPUS", up.vcpus.as_str()),
        ],
    );

    let xml_path = up.tmp.path().join("domain.xml");
    write_text(&xml_path, &rendered)?;

    // No daemon needed: this only checks the rendered file against the schema
    // that ships with libvirt. A template typo is caught before anything is
    // defined.
    if have("virt-xml-validate") {
        let mut validate = Command::new("virt-xml-validate");
        validate.arg(&xml_path).arg("domain");
        run_command(&cfg, &mut validate).map_err(|error| {
            anyhow!(
                "rendered {} is not a valid libvirt domain ({error})",
                xml_path.display()
            )
        })?;
    } else {
        detail!("virt-xml-validate not found; skipping schema check");
    }

    if cfg.dry_run {
        say!("--- domain.xml ---");
        print!("{rendered}");
        say!("--- end domain.xml ---");
    }
    Ok(())
}

fn start_domain(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();
    up.boot_start = Some(Instant::now());

    let domain_path = up.run_dir.join("domain.xml");
    let domain_arg = domain_path.to_string_lossy().into_owned();
    let mut install = elevated(&cfg, "install");
    install
        .args(["-m", "0644"])
        .arg(up.tmp.path().join("domain.xml"))
        .arg(&up.run_dir);
    run_command(&cfg, &mut install)?;
    virsh_run(&cfg, &["define", &domain_arg])?;
    virsh_run(&cfg, &["start", &up.name])?;

    if cfg.dry_run {
        return Ok(());
    }

    // libvirt returns success only once QEMU is running, but it can still exit
    // a moment later (a bad backing chain, a device failure). One cheap check,
    // while the sudo timestamp is warm, beats waiting out the full timeout.
    thread::sleep(Duration::from_secs(3));
    let state = virsh_text(&cfg, &["domstate", &up.name])
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    if state != "running" {
        warn!(
            "domain {} is {}, not running",
            up.name,
            if state.is_empty() {
                "gone"
            } else {
                state.as_str()
            }
        );
        diagnose_boot(&cfg, &up.name, &up.run_dir);
        bail!(
            "boot failed; inspect {}, then skybox vm down {} --keep",
            up.run_dir.display(),
            up.id
        );
    }
    Ok(())
}

fn wait_for_ssh(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();

    if cfg.dry_run {
        detail!(
            "would wait up to {}s for ssh on 127.0.0.1:{}",
            up.boot_timeout,
            up.port
        );
        return Ok(());
    }

    detail!("waiting for ssh (up to {}s)", up.boot_timeout);
    let started = up.boot_start.unwrap_or_else(Instant::now);
    let deadline = started + Duration::from_secs(up.boot_timeout);
    let mut ready = false;
    while Instant::now() < deadline {
        if vm_ssh_ok(&up.key, up.port, &["true"]) {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_secs(2));
    }

    if !ready {
        warn!("ssh did not answer within {}s", up.boot_timeout);
        diagnose_boot(&cfg, &up.name, &up.run_dir);
        bail!(
            "boot failed; inspect {}, then skybox vm down {} --keep",
            up.run_dir.display(),
            up.id
        );
    }

    let elapsed = started.elapsed().as_secs();
    detail!("ssh is up ({}s); waiting for cloud-init", elapsed);
    match vm_ssh(
        &up.key,
        up.port,
        &["timeout 240 cloud-init status --wait >/dev/null 2>&1 || true"],
    ) {
        Ok(status) if status.success() => {}
        _ => warn!("cloud-init did not finish cleanly; the guest is still usable"),
    }
    Ok(())
}

fn agent_access(up: &mut Up) -> Result<()> {
    let cfg = up.cfg.clone();

    // The boot may have lasted longer than sudo's timestamp. Only an explicit
    // non-invoking owner needs sudo for SSH files; the default self-owned path
    // writes directly as the invoking user.
    if !cfg.dry_run && !cfg.ssh_owner_self {
        warm_sudo(&cfg)?;
    }

    let known_hosts = up.tmp.path().join("known_hosts");
    let strict;

    if cfg.dry_run {
        write_text(&known_hosts, "")?;
        strict = "accept-new";
        detail!("dry-run: no host key scanned; StrictHostKeyChecking=accept-new");
    } else {
        // Pin the guest's host key. A fresh overlay has a fresh host key every
        // run, so each run keeps its own known_hosts rather than accumulating.
        let mut scan = Command::new("ssh-keyscan");
        let scan_port = up.port.to_string();
        scan.args(["-p", scan_port.as_str(), "-t", "ed25519", "127.0.0.1"])
            .stderr(Stdio::null());
        let out = scan
            .output()
            .map_err(|error| anyhow!("ssh-keyscan: {error}"))?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        write_text(&known_hosts, &text)?;
        if text.trim().is_empty() {
            warn!("could not read the guest host key; using StrictHostKeyChecking=accept-new");
            strict = "accept-new";
        } else {
            strict = "yes";
        }
    }
    up.strict = strict == "yes";

    if cfg.dry_run {
        let mut record = RunRecord::starting(&cfg, &up.id, up.port);
        record.phase = state::READY.to_string();
        record.strict = up.strict;
        let mut records = state::load_records(&cfg).unwrap_or_default();
        records.retain(|record| record.id != up.id);
        records.push(record);
        let rendered = access::render_config(&cfg, &records, "");
        say!("--- ssh config ---");
        print!("{}", rendered.generated);
        say!("--- end ssh config ---");
        detail!("would write {}", cfg.generated_ssh_config().display());
        detail!("would update {}", cfg.user_ssh_config().display());
        detail!("would write {}", cfg.ssh_status_all().display());
        return Ok(());
    }

    access::ensure_ssh_dirs(&cfg)?;
    access::ensure_run_dir(&cfg, &up.id)?;
    access::install_file(&cfg, &up.key, &cfg.ssh_key(&up.id), "0600")?;
    access::install_file(&cfg, &known_hosts, &cfg.ssh_known_hosts(&up.id), "0644")?;

    let mut record = match state::load_record(&cfg, &up.id)? {
        Some(record) => record,
        None => RunRecord::starting(&cfg, &up.id, up.port),
    };
    record.port = up.port;
    record.alias = up.alias.clone();
    record.strict = up.strict;
    record.phase = state::READY.to_string();

    let staged_status = up.tmp.path().join("run-status");
    write_text(&staged_status, &record.status_text())?;
    access::install_file(&cfg, &staged_status, &cfg.ssh_status(&up.id), "0644")?;
    state::save_record(&cfg, &record)?;

    let records = state::load_records(&cfg)?;
    let existing = access::read_existing(&cfg)?;
    let rendered = access::render_config(&cfg, &records, &existing);
    access::install_config(&cfg, &rendered, up.tmp.path())?;
    state::write_last_id(
        &cfg,
        state::latest_ready(&records).map(|record| record.id.as_str()),
    )?;
    detail!("agent alias {} is ready", up.alias);
    Ok(())
}

fn diagnose_boot(cfg: &Config, name: &str, run_dir: &Path) {
    if let Ok(out) = virsh_output(cfg, &["domstate", name]) {
        eprint!("{}", String::from_utf8_lossy(&out.stdout));
        eprint!("{}", String::from_utf8_lossy(&out.stderr));
    }
    let serial = run_dir.join("serial.log");
    if elevated_exists(cfg, &serial, "-r") {
        eprintln!("--- serial.log (tail) ---");
        let mut tail = elevated(cfg, "tail");
        tail.args(["-n", "30"]).arg(&serial);
        let _ = tail.status();
    }
}

const STAGES: &[Stage<Up>] = &[
    ("preflight", preflight),
    ("reserve", reserve),
    ("host directories", host_directories),
    ("base image", base_image),
    ("ssh key", ssh_key),
    ("cloud-init seed", cloud_init_seed),
    ("run directory", run_directory),
    ("domain XML", domain_xml),
    ("start domain", start_domain),
    ("wait for ssh", wait_for_ssh),
    ("agent access", agent_access),
];

pub fn run(cfg: Config, args: UpArgs) -> Result<()> {
    require_not_root(&cfg)?;
    validate_ssh_owner(&cfg).map_err(anyhow::Error::msg)?;
    let dry_run = cfg.dry_run || args.dry_run;
    let _lock = if dry_run {
        None
    } else {
        Some(state::StateLock::acquire(&cfg)?)
    };

    let mut up = Up::new(cfg, args)?;
    up.banner();
    crate::ui::run_stages(&mut up, STAGES)?;
    up.summary();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{account_by_uid, test_config};

    fn temp_config(dir: &Path) -> Config {
        let mut cfg = test_config();
        cfg.sudo = true;
        cfg.root = dir.join("root");
        cfg.images = cfg.root.join("images");
        cfg.runs = cfg.root.join("runs");
        cfg.base = cfg.images.join("base.qcow2");
        cfg.state = dir.join("state");
        cfg.agent_home = dir.join("owner-home");
        cfg.ssh_dir = dir.join("data/skybox/vm/ssh");
        cfg
    }

    fn args() -> UpArgs {
        UpArgs {
            id: Some("probe".to_string()),
            port: None,
            mem: "1G".to_string(),
            cpus: "1".to_string(),
            disk: "1G".to_string(),
            timeout: 1,
            dry_run: false,
        }
    }

    #[test]
    fn missing_agent_user_is_refused_before_lock_or_state_changes() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = temp_config(temp.path());
        cfg.agent_user = "skybox-no-such-user".to_string();
        cfg.agent_group = "skybox-no-such-group".to_string();
        cfg.ssh_owner_self = false;

        let error = run(cfg.clone(), args()).unwrap_err().to_string();
        assert!(error.contains("skybox-no-such-user"), "{error}");
        assert!(error.contains("does not exist"), "{error}");
        assert!(!cfg.root.exists());
        assert!(!cfg.state.exists());
        assert!(!cfg.lock_path().exists());
        assert!(!cfg.ssh_dir.exists());
    }

    #[test]
    fn missing_agent_group_is_refused_before_lock_or_state_changes() {
        let temp = tempfile::tempdir().unwrap();
        let current = account_by_uid(unsafe { libc::getuid() }).expect("current passwd account");
        let mut cfg = temp_config(temp.path());
        cfg.agent_user = current.name;
        cfg.agent_group = "skybox-no-such-group".to_string();
        cfg.ssh_owner_self = false;

        let error = run(cfg.clone(), args()).unwrap_err().to_string();
        assert!(error.contains("skybox-no-such-group"), "{error}");
        assert!(error.contains("does not exist"), "{error}");
        assert!(!cfg.root.exists());
        assert!(!cfg.state.exists());
        assert!(!cfg.lock_path().exists());
        assert!(!cfg.ssh_dir.exists());
    }
}
