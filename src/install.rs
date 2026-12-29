//! Setting up a server, either new or from a backup.

use crate::config::{self, Config, Secrets};
use crate::util::*;
use crate::{backup, DATA, ETC, STATE};
use std::fs;
use std::thread::sleep;
use std::time::Duration;

pub const FORGEJO: &str = "15.0.15"; // long-term support
const SHA_AMD64: &str = "aa6bd5f5705836f849205bf9784a57e6beb44320b6ba3f0cb7c6174ca7d64921";
const SHA_ARM64: &str = "f3b2e1c7a34166289f7f4f487eddb44821e08b49460ce53aac37843be40f044d";
pub const BIN: &str = "/usr/local/bin/forgejo";
pub const INI: &str = "/etc/forgejo/app.ini";
const CADDYFILE: &str = "/etc/caddy/Caddyfile";

// Without a start limit, Forgejo comes back by itself once, for example, the disk has room again.
const FORGEJO_UNIT: &str = "[Unit]
Description=Forgejo
After=network-online.target
Wants=network-online.target
StartLimitIntervalSec=0

[Service]
User=git
Group=git
WorkingDirectory=/var/lib/forgejo
Environment=HOME=/var/lib/forgejo USER=git
ExecStartPre=-/usr/local/bin/repo-sovereign clear-locks
ExecStart=/usr/local/bin/forgejo web --config /etc/forgejo/app.ini
Restart=always
RestartSec=4
NoNewPrivileges=true
PrivateTmp=true
PrivateDevices=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/forgejo
CapabilityBoundingSet=
LockPersonality=true
ProtectClock=true
ProtectControlGroups=true
ProtectHostname=true
ProtectKernelLogs=true
ProtectKernelModules=true
ProtectKernelTunables=true
ProtectProc=invisible
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
RestrictNamespaces=true
RestrictRealtime=true
RestrictSUIDSGID=true
SystemCallArchitectures=native

[Install]
WantedBy=multi-user.target
";

fn job_unit(what: &str, text: &str) -> String {
    format!(
        "[Unit]\nDescription={text}\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nType=oneshot\nEnvironment=HOME=/root\nExecStart=/usr/local/bin/repo-sovereign {what}\n"
    )
}

fn timer_unit(text: &str, when: &str) -> String {
    format!(
        "[Unit]\nDescription={text}\n\n[Timer]\nOnCalendar={when}\nRandomizedDelaySec=20min\n\
         Persistent=true\n\n[Install]\nWantedBy=timers.target\n"
    )
}

pub fn need_root() -> Res<()> {
    if output(cmd("id", &["-u"]))? == "0" {
        Ok(())
    } else {
        Err("run this as root".into())
    }
}

fn step(text: &str) {
    println!("==> {text}");
}

/// Refuse anything but a fresh server, so nothing that is already there gets replaced.
fn check_server() -> Res<()> {
    need_root()?;
    let os = fs::read_to_string("/etc/os-release").unwrap_or_default();
    if !os.lines().any(|l| l == "ID=ubuntu" || l == "ID=debian") {
        return Err("only Ubuntu and Debian are supported".into());
    }
    if exists(&format!("{ETC}/installed")) {
        return Err("repo-sovereign is already installed here".into());
    }
    if !exists(&format!("{ETC}/started")) {
        // After a failed attempt these are ours, and running the same command again must work.
        for p in [CADDYFILE, INI, BIN, DATA, "/etc/systemd/system/forgejo.service"] {
            if exists(p) {
                return Err(format!("{p} already exists. repo-sovereign needs a fresh server"));
            }
        }
    }
    Ok(())
}

pub fn apt(args: &[&str]) -> Res<()> {
    let mut c = cmd("apt-get", &["-qq", "-o", "DPkg::Lock::Timeout=120"]);
    c.args(args).env("DEBIAN_FRONTEND", "noninteractive").env("NEEDRESTART_SUSPEND", "1");
    c.stdout(std::process::Stdio::null());
    run(c)
}

fn prepare(backup_env: Option<String>) -> Res<()> {
    // Read this before changing anything, so a mistake in it costs nothing.
    let env = match backup_env {
        Some(p) => {
            let t = fs::read_to_string(&p).map_err(|e| format!("could not read {p}: {e}"))?;
            config::parse_env(&t)?;
            t
        }
        None => String::new(),
    };
    make_dir(ETC, 0o700)?;
    make_dir(STATE, 0o711)?;
    write_file(&format!("{ETC}/started"), 0o600, "")?;
    write_file(&format!("{ETC}/backup.env"), 0o600, &env)?;

    step("Installing Caddy, restic, git, SQLite and fail2ban");
    apt(&["update"])?;
    apt(&["install", "-y", "ca-certificates", "caddy", "curl", "fail2ban", "git", "nftables", "openssh-server", "restic", "sqlite3"])?;

    let new = download_forgejo()?;
    put_forgejo(&new)?;

    if output(cmd("id", &["-u", "git"])).is_err() {
        run(cmd("useradd", &["--system", "--user-group", "--home-dir", DATA, "--shell", "/bin/bash", "git"]))?;
    }
    copy_self()
}

/// Downloads Forgejo, checks it, and returns where it is.
pub fn download_forgejo() -> Res<String> {
    step(&format!("Downloading Forgejo {FORGEJO}"));
    let (arch, sha) = match std::env::consts::ARCH {
        "x86_64" => ("amd64", SHA_AMD64),
        "aarch64" => ("arm64", SHA_ARM64),
        a => return Err(format!("{a} processors are not supported")),
    };
    let url = format!("https://codeberg.org/forgejo/forgejo/releases/download/v{FORGEJO}/forgejo-{FORGEJO}-linux-{arch}");
    let tmp = format!("{STATE}/forgejo.download");
    run(cmd("curl", &["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--retry", "3", "-o", &tmp, &url]))?;
    let got = output(cmd("sha256sum", &[&tmp]))?;
    if got.split_whitespace().next() != Some(sha) {
        let _ = fs::remove_file(&tmp);
        return Err("the Forgejo download does not match its expected checksum".into());
    }
    Ok(tmp)
}

/// Puts a program in place through a rename, which also works while the old one is running.
fn put_program(from: &str, to: &str) -> Res<()> {
    let new = format!("{to}.new");
    run(cmd("install", &["-m", "755", from, &new]))?;
    fs::rename(&new, to).map_err(|e| format!("could not replace {to}: {e}"))
}

pub fn put_forgejo(download: &str) -> Res<()> {
    put_program(download, BIN)?;
    let _ = fs::remove_file(download);
    Ok(())
}

pub fn copy_self() -> Res<()> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if me.to_str() != Some("/usr/local/bin/repo-sovereign") {
        put_program(&me.to_string_lossy(), "/usr/local/bin/repo-sovereign")?;
    }
    Ok(())
}

/// Adds settings that are missing from an older app.ini. True if there were any.
pub fn update_ini() -> Res<bool> {
    let old = fs::read_to_string(INI).map_err(|e| format!("could not read {INI}: {e}"))?;
    let Some(new) = config::app_ini_update(&old) else { return Ok(false) };
    write_file(INI, 0o640, &new)?;
    run(cmd("chown", &["root:git", INI]))?;
    Ok(true)
}

pub fn forgejo_version() -> Res<String> {
    let text = output(cmd(BIN, &["--version"]))?;
    let v = text.split_whitespace().skip_while(|w| *w != "version").nth(1).unwrap_or("");
    Ok(v.split('+').next().unwrap_or("").to_string())
}

pub fn units() -> Vec<(&'static str, String)> {
    vec![
        ("forgejo.service", FORGEJO_UNIT.to_string()),
        ("repo-sovereign-backup.service", job_unit("backup", "Back up Forgejo")),
        ("repo-sovereign-backup.timer", timer_unit("Nightly Forgejo backup", "*-*-* 03:00")),
        ("repo-sovereign-check.service", job_unit("check", "Test that the Forgejo backup can be restored")),
        ("repo-sovereign-check.timer", timer_unit("Weekly Forgejo backup test", "Sun *-*-* 04:30")),
        ("repo-sovereign-watch.service", job_unit("watch", "Look for problems and send alerts")),
        ("repo-sovereign-watch.timer", "[Unit]\nDescription=Look for problems every 10 minutes\n\n[Timer]\nOnBootSec=5min\nOnUnitInactiveSec=10min\n\n[Install]\nWantedBy=timers.target\n".into()),
    ]
}

pub fn write_units() -> Res<()> {
    for (name, text) in units() {
        write_file(&format!("/etc/systemd/system/{name}"), 0o644, &text)?;
    }
    run(cmd("systemctl", &["daemon-reload"]))
}

/// The git user may have another number on this server.
pub fn fix_owners() -> Res<()> {
    run(cmd("chown", &["-R", "git:git", DATA]))?;
    run(cmd("chown", &["-R", "root:git", "/etc/forgejo"]))
}

/// Tries twice, because something else can hold a web port for a moment, and says why it failed.
fn start_caddy() -> Res<()> {
    if output(cmd("systemctl", &["restart", "caddy"])).is_ok() {
        return Ok(());
    }
    let look = |c| output(c).unwrap_or_else(|e| e);
    let log = look(cmd("journalctl", &["-u", "caddy", "-n", "8", "-o", "cat", "--no-pager"]));
    let ports = look(cmd("ss", &["-Hltnp", "( sport = :80 or sport = :443 )"]));
    println!("Caddy, the web server, did not start. Its last messages:\n{log}\nUsing the web ports now:\n{ports}\nTrying once more.");
    sleep(Duration::from_secs(5));
    output(cmd("systemctl", &["restart", "caddy"])).map(|_| ()).map_err(|e| format!("Caddy does not start; the reason is above. {e}"))
}

fn finish(c: &Config) -> Res<()> {
    step("Starting Forgejo and HTTPS");
    write_units()?;
    write_file(CADDYFILE, 0o644, &config::caddyfile(c))?;
    run(cmd("systemctl", &["enable", "-q", "--now", "forgejo"]))?;
    wait_healthy()?;
    start_caddy()?;
    crate::guard::set_up()
}

pub fn healthy() -> bool {
    output(cmd("curl", &["-fsS", "-m", "5", "http://127.0.0.1:3000/api/healthz"])).is_ok()
}

pub fn wait_healthy() -> Res<()> {
    wait_for_start(60)
}

/// Waits until Forgejo answers. Gives up early if it keeps crashing.
pub fn wait_for_start(seconds: u64) -> Res<()> {
    let restarts = || output(cmd("systemctl", &["show", "-P", "NRestarts", "forgejo"])).ok().and_then(|n| n.parse::<u64>().ok()).unwrap_or(0);
    let before = restarts();
    for _ in 0..seconds {
        if healthy() {
            return Ok(());
        }
        let gave_up = output(cmd("systemctl", &["is-failed", "forgejo"])).is_ok();
        if gave_up || restarts() > before + 4 {
            return Err("Forgejo keeps stopping. See: journalctl -u forgejo".into());
        }
        sleep(Duration::from_secs(1));
    }
    Err("Forgejo did not start. See: journalctl -u forgejo".into())
}

fn enable_timers() -> Res<()> {
    run(cmd("systemctl", &["enable", "-q", "--now", "repo-sovereign-backup.timer", "repo-sovereign-check.timer"]))?;
    write_file(&format!("{ETC}/installed"), 0o600, "")
}

pub fn install(c: &Config, admin: &str, email: &str, backup_env: Option<String>) -> Res<()> {
    check_server()?;
    prepare(backup_env)?;
    write_file(&format!("{ETC}/repo-sovereign.conf"), 0o600, &c.render())?;

    step("Checking the backup storage");
    let pw = format!("{ETC}/backup-password");
    if !exists(&pw) {
        let secret = output(cmd(BIN, &["generate", "secret", "SECRET_KEY"]))?;
        write_file(&pw, 0o600, &secret)?;
    }
    backup::open_or_create()?;

    run(cmd("install", &["-d", "-o", "git", "-g", "git", "-m", "750", DATA]))?;
    run(cmd("install", &["-d", "-o", "root", "-g", "git", "-m", "750", "/etc/forgejo"]))?;
    if !exists(INI) {
        let secret = |k: &str| output(cmd(BIN, &["generate", "secret", k]));
        let s = Secrets {
            secret_key: secret("SECRET_KEY")?,
            internal_token: secret("INTERNAL_TOKEN")?,
            jwt: secret("JWT_SECRET")?,
        };
        write_file(INI, 0o640, &config::app_ini(&c.domain, &s))?;
        run(cmd("chown", &["root:git", INI]))?;
    }
    finish(c)?;

    let users = output(as_git(&[BIN, "--config", INI, "admin", "user", "list"]))?;
    let mut password = None;
    if users.lines().count() <= 1 {
        let out = output(as_git(&[
            BIN, "--config", INI, "admin", "user", "create", "--admin", "--username", admin,
            "--email", email, "--random-password", "--must-change-password",
        ]))?;
        password = out.lines().find_map(|l| l.strip_prefix("generated random password is '")).map(|p| p.trim_end_matches('\'').to_string());
        if password.is_none() {
            return Err("the first account was created, but its password could not be read".into());
        }
    }

    step("Making the first backup and testing it");
    let tested = backup::backup().and_then(|_| backup::check());
    if tested.is_ok() {
        enable_timers()?;
    }
    println!("\nYour code host: https://{}/", c.domain);
    if let Some(p) = password {
        println!("Sign in as {admin} with this one-time password: {p}");
    }
    println!(
        "\nIMPORTANT: copy {pw} to a safe place off this server.\n\
         Without it, nobody can open the backups, including you.\n\n\
         Next: run `repo-sovereign alerts-setup`, so that you hear about problems."
    );
    tested
}

pub fn restore(repo: &str, password_file: &str, backup_env: Option<String>) -> Res<()> {
    check_server()?;
    let pw = fs::read_to_string(password_file).map_err(|e| format!("could not read {password_file}: {e}"))?;
    if exists(&format!("{DATA}/data")) {
        return Err(format!("{DATA} already has data in it"));
    }
    prepare(backup_env)?;
    write_file(&format!("{ETC}/backup-password"), 0o600, pw.trim())?;

    step("Fetching the latest backup");
    let tmp = TempDir::new(&format!("{STATE}/restore"))?;
    backup::fetch(repo, &tmp.0)?;
    let text = fs::read_to_string(format!("{}{ETC}/repo-sovereign.conf", tmp.0)).map_err(|e| format!("the backup has no repo-sovereign.conf: {e}"))?;
    let mut c = Config::parse(&text)?;
    c.backup_repo = repo.to_string();
    write_file(&format!("{ETC}/repo-sovereign.conf"), 0o600, &c.render())?;

    if exists(DATA) {
        fs::remove_dir(DATA).map_err(|e| format!("{DATA} is not empty: {e}"))?;
    }
    run(cmd("mv", &["-T", &format!("{}{DATA}", tmp.0), DATA]))?;
    if exists("/etc/forgejo") {
        fs::remove_dir("/etc/forgejo").map_err(|e| format!("/etc/forgejo is not empty: {e}"))?;
    }
    run(cmd("mv", &["-T", &format!("{}/etc/forgejo", tmp.0), "/etc/forgejo"]))?;
    fix_owners()?;
    update_ini()?;
    finish(&c)?;
    enable_timers()?;
    println!("\nRestored. Point {} at this server, then open https://{}/", c.domain, c.domain);
    println!("Alerts and checks are not part of the backup: run alerts-setup and ci-setup again if you used them.");
    println!("If the old server still exists, turn it off: both would back up to the same place.");
    Ok(())
}
