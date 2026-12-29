//! Backups, and the test that proves they can be restored.

use crate::config::{self, Config};
use crate::install::{healthy, wait_healthy};
use crate::util::*;
use crate::{DATA, ETC, STATE};
use std::fs::{self, File};
use std::process::Command;

fn load() -> Res<Config> {
    let p = format!("{ETC}/ownforge.conf");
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
fn lock() -> Res<File> {
    let f = File::create("/run/ownforge.lock").map_err(|e| format!("could not lock: {e}"))?;
    f.try_lock().map_err(|_| "another backup or check is running".to_string())?;
    Ok(f)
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
            if let Err(e) = run(cmd("systemctl", &["start", "forgejo"])) {
                eprintln!("ownforge: Forgejo was not started again: {e}");
            }
        }
    }
}

pub fn backup() -> Res<()> {
    let c = load()?;
    let _lock = lock()?;
    let was_running = output(cmd("systemctl", &["is-active", "forgejo"])).is_ok();
    {
        // Stopped so that the database and the repositories are from the same moment.
        let _restart = Restart(was_running);
        run(cmd("systemctl", &["stop", "forgejo"]))?;
        run(restic(&c.backup_repo, &[
            "backup", "--tag", "ownforge", "--exclude", &format!("{DATA}/data/tmp"),
            DATA, "/etc/forgejo", &format!("{ETC}/ownforge.conf"),
        ])?)?;
    }
    if was_running {
        wait_healthy()?;
    }
    run(restic(&c.backup_repo, &[
        "forget", "--tag", "ownforge", "--group-by", "tags", "--keep-last", "7", "--keep-daily", "7",
        "--keep-weekly", "5", "--keep-monthly", "12", "--prune",
    ])?)?;
    println!("Backup finished.");
    Ok(())
}

pub fn fetch(repo: &str, to: &str) -> Res<()> {
    run(restic(repo, &["restore", "latest", "--tag", "ownforge", "--target", to])?)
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
    let c = load()?;
    let _lock = lock()?;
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
    println!("Forgejo:      {}", if healthy() { "running" } else { "NOT RUNNING" });
    let caddy = output(cmd("systemctl", &["is-active", "caddy"])).is_ok();
    println!("HTTPS:        {}", if caddy { "running" } else { "NOT RUNNING" });
    println!("Backups in:   {}", c.backup_repo);
    match output(restic(&c.backup_repo, &["snapshots", "--tag", "ownforge", "--group-by", "tags", "--latest", "1", "--compact"])?) {
        Ok(t) => println!("Last backup:\n{t}"),
        Err(e) => println!("Last backup:  UNKNOWN: {e}"),
    }
    let last = fs::read_to_string(format!("{STATE}/last-check")).unwrap_or("never\n".into());
    print!("Last test:    {last}");
    crate::ci::status();
    Ok(())
}
