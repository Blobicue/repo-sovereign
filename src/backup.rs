//! Backups, and the test that proves they can be restored.

use crate::config::{self, Config};
use crate::install::{healthy, wait_healthy};
use crate::util::*;
use crate::{DATA, ETC, STATE};
use std::fs::{self, File};
use std::process::Command;

fn load() -> Res<Config> {
    let p = format!("{ETC}/repo-sovereign.conf");
    Config::parse(&fs::read_to_string(&p).map_err(|e| format!("could not read {p}: {e}"))?)
}

fn restic(repo: &str, args: &[&str]) -> Res<Command> {
    let env = fs::read_to_string(format!("{ETC}/backup.env")).map_err(|e| format!("could not read backup.env: {e}"))?;
    let mut c = cmd("restic", &["-q", "-r", repo, "--password-file", &format!("{ETC}/backup-password")]);
    c.args(args).envs(config::parse_env(&env)?);
    c.env("RESTIC_CACHE_DIR", format!("{STATE}/cache"));
    Ok(c)
}

/// Only one backup or check at a time. The lock ends with the process.
pub fn lock() -> Res<File> {
    let f = File::create("/run/repo-sovereign.lock").map_err(|e| format!("could not lock: {e}"))?;
    f.try_lock().map_err(|_| "another repo-sovereign task is running".to_string())?;
    Ok(f)
}

/// An import holds the lock while it copies one repository, which can take long.
pub fn wait_for_lock() -> Res<File> {
    for i in 0..3 * 3600 / 2 {
        match lock() {
            Ok(f) => return Ok(f),
            Err(_) if i == 0 => println!("Waiting for another repo-sovereign task to finish."),
            Err(_) => {}
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    lock()
}

pub fn open_or_create() -> Res<()> {
    let repo = load()?.backup_repo;
    let Err(why) = output(restic(&repo, &["cat", "config"])?) else {
        return Ok(());
    };
    output(restic(&repo, &["init"])?)
        .map(|_| ())
        .map_err(|e| format!("could not open or create the backup storage.\nOpening: {why}\nCreating: {e}"))
}

/// Starts Forgejo again however the backup ends.
struct Restart(bool);

impl Drop for Restart {
    fn drop(&mut self) {
        if self.0 {
            match run(cmd("systemctl", &["start", "forgejo"])) {
                Ok(()) => drop(fs::remove_file(stopped_mark())),
                Err(e) => eprintln!("repo-sovereign: Forgejo was not started again: {e}"),
            }
        }
    }
}

/// This file exists while a backup has Forgejo stopped. If the backup is killed, the file stays,
/// and shows that Forgejo is off by accident and not because the owner turned it off.
fn stopped_mark() -> String {
    format!("{STATE}/stopped-for-backup")
}

/// Turns Forgejo back on if a backup was killed while it was off.
pub fn recover() -> Res<()> {
    if !exists(&stopped_mark()) {
        return Ok(());
    }
    // A backup that is still running turns it on by itself.
    let Ok(_lock) = lock() else { return Ok(()) };
    run(cmd("systemctl", &["start", "forgejo"]))?;
    fs::remove_file(stopped_mark()).map_err(|e| e.to_string())?;
    eprintln!("Forgejo was still off after an interrupted backup. It is on again.");
    wait_healthy()
}

pub fn backup() -> Res<()> {
    let _lock = wait_for_lock()?;
    backup_now(true)
}

/// Needs the lock. With `restart` false, Forgejo is left stopped.
pub fn backup_now(restart: bool) -> Res<()> {
    let c = load()?;
    let was_running = restart && (exists(&stopped_mark()) || output(cmd("systemctl", &["is-active", "forgejo"])).is_ok());
    {
        // Stopped so that the database and the repositories are from the same moment.
        if was_running {
            write_file(&stopped_mark(), 0o600, "")?;
        }
        let _restart = Restart(was_running);
        run(cmd("systemctl", &["stop", "forgejo"]))?;
        run(restic(&c.backup_repo, &[
            "backup", "--tag", "repo-sovereign", "--exclude", &format!("{DATA}/data/tmp"),
            DATA, "/etc/forgejo", &format!("{ETC}/repo-sovereign.conf"),
        ])?)?;
    }
    if was_running {
        wait_healthy()?;
    }
    run(restic(&c.backup_repo, &[
        "forget", "--tag", "repo-sovereign", "--group-by", "tags", "--keep-last", "7", "--keep-daily", "7",
        "--keep-weekly", "5", "--keep-monthly", "12", "--prune",
    ])?)?;
    write_file(&format!("{STATE}/last-backup"), 0o600, "")?;
    println!("Backup finished.");
    Ok(())
}

pub fn fetch_latest(to: &str) -> Res<()> {
    fetch(&load()?.backup_repo, to)
}

pub fn fetch(repo: &str, to: &str) -> Res<()> {
    run(restic(repo, &["restore", "latest", "--tag", "repo-sovereign", "--target", to])?)
}

/// Restore the latest backup beside the live server and start Forgejo from it.
///
/// It runs with no network of its own, so it cannot reach the live server, send mail or call
/// webhooks, and its files are mounted over the real paths only inside its own view of the disk.
const CHECK_SCRIPT: &str = r#"
set -eu
ip link set lo up
mount --bind "$1/var/lib/forgejo" /var/lib/forgejo
mount --bind "$1/etc/forgejo" /etc/forgejo
export HOME=/var/lib/forgejo USER=git
cd /
runuser -u git -- /usr/local/bin/forgejo web --config /etc/forgejo/app.ini >"$1/forgejo.log" 2>&1 &
i=0
until curl -fsS -m 5 http://127.0.0.1:3000/api/healthz >/dev/null 2>&1; do
  i=$((i + 1))
  if [ "$i" -gt 120 ]; then tail -n 20 "$1/forgejo.log" >&2; exit 1; fi
  sleep 0.5
done
"#;

pub fn check() -> Res<()> {
    let _lock = wait_for_lock()?;
    check_now()
}

/// Needs the lock.
pub fn check_now() -> Res<()> {
    let c = load()?;
    let result = check_latest(&c);
    let line = match &result {
        Ok(n) => format!("passed, {n} repositories"),
        Err(e) => format!("FAILED: {}", e.replace('\n', " ")),
    };
    let now = output(cmd("date", &["-u", "+%Y-%m-%d %H:%M UTC"]))?;
    write_file(&format!("{STATE}/last-check"), 0o600, &format!("{now} {line}\n"))?;
    println!("Backup test {line}.");
    result.map(|_| ())
}

fn check_latest(c: &Config) -> Res<usize> {
    let tmp = TempDir::new(&format!("{STATE}/check"))?;
    fetch(&c.backup_repo, &tmp.0)?;
    run(cmd("chown", &["-R", "git:git", &format!("{}{DATA}", tmp.0)]))?;
    run(cmd("chown", &["-R", "root:git", &format!("{}/etc/forgejo", tmp.0)]))?;

    let db = format!("{}{DATA}/data/forgejo.db", tmp.0);
    let sql = |q: &str| output(as_git(&["sqlite3", &db, q]));
    let ok = sql("PRAGMA integrity_check")?;
    if ok != "ok" {
        return Err(format!("the database is damaged: {ok}"));
    }
    let list = sql("SELECT lower(owner_name) || '/' || lower_name FROM repository")?;
    let mut n = 0;
    for r in list.lines() {
        let path = format!("{}{DATA}/repositories/{r}.git", tmp.0);
        output(as_git(&["git", "-C", &path, "fsck", "--full", "--no-dangling", "--no-progress"]))
            .map_err(|e| format!("repository {r}: {e}"))?;
        n += 1;
    }
    run(cmd("unshare", &["--net", "--mount", "--pid", "--fork", "--kill-child", "sh", "-c", CHECK_SCRIPT, "sh", &tmp.0]))
        .map_err(|_| "Forgejo did not start from the backup".to_string())?;
    Ok(n)
}

pub fn status() -> Res<()> {
    let c = load()?;
    println!("Address:      https://{}/", c.domain);
    let version = crate::install::forgejo_version().unwrap_or_default();
    println!("Forgejo:      {version} {}", if healthy() { "running" } else { "NOT RUNNING" });
    let caddy = output(cmd("systemctl", &["is-active", "caddy"])).is_ok();
    println!("HTTPS:        {}", if caddy { "running" } else { "NOT RUNNING" });
    println!("Backups in:   {}", c.backup_repo);
    match output(restic(&c.backup_repo, &["snapshots", "--tag", "repo-sovereign", "--group-by", "tags", "--latest", "1", "--compact"])?) {
        Ok(t) => println!("Last backup:\n{t}"),
        Err(e) => println!("Last backup:  UNKNOWN: {e}"),
    }
    let last = fs::read_to_string(format!("{STATE}/last-check")).unwrap_or("never\n".into());
    print!("Last test:    {last}");
    crate::ci::status();
    let alerts = exists(&format!("{ETC}/alert-url")) || exists(&format!("{ETC}/heartbeat-url"));
    println!("Alerts:       {}", if alerts { "on" } else { "NOT SET UP. Run: repo-sovereign alerts-setup" });
    if let Some(v) = crate::update::available() {
        println!("Update:       repo-sovereign {v} is out. See {}", crate::update::PAGE);
    }
    let problems = crate::watch::problems();
    println!("Problems:     {}", if problems.is_empty() { "none".into() } else { problems.join("\n              ") });
    Ok(())
}
