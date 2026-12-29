//! Moving to the versions this ownforge was built for, and back again if that goes wrong.

use crate::install::{self, forgejo_version, wait_for_start, BIN, FORGEJO};
use crate::util::*;
use crate::{backup, DATA, ETC, STATE};
use std::fs;
use std::time::Duration;

const OWN: &str = "/usr/local/bin/ownforge";

fn numbers(v: &str) -> Res<Vec<u64>> {
    v.split('.').map(|p| p.parse().map_err(|_| format!("'{v}' is not a version"))).collect()
}

fn systemctl(args: &[&str]) -> Res<()> {
    run(cmd("systemctl", args))
}

/// Copies of the programs and unit files that an upgrade replaces.
fn replaced() -> Vec<String> {
    let mut v = vec![BIN.to_string(), OWN.to_string()];
    v.extend(install::units().into_iter().map(|(n, _)| format!("/etc/systemd/system/{n}")));
    v
}

fn keep(dir: &str) -> Res<()> {
    for p in replaced().iter().filter(|p| exists(p)) {
        run(cmd("cp", &["-p", p, dir]))?;
    }
    Ok(())
}

fn put_back(dir: &str) -> Res<()> {
    for p in replaced() {
        let saved = format!("{dir}/{}", p.rsplit('/').next().unwrap_or(""));
        if exists(&saved) {
            // Through a new file and a rename, because a running program cannot be overwritten.
            run(cmd("cp", &["-p", &saved, &format!("{p}.new")]))?;
            fs::rename(format!("{p}.new"), &p).map_err(|e| format!("could not put {p} back: {e}"))?;
        }
    }
    systemctl(&["daemon-reload"])
}

fn refresh_checks() -> Res<()> {
    if output(cmd("systemctl", &["is-active", "ownforge-ci"])).is_ok() {
        systemctl(&["restart", "ownforge-ci"])?;
    }
    Ok(())
}

/// Runs the upgrade as a service of its own, so that a lost connection cannot stop it halfway.
pub fn start() -> Res<()> {
    const UNIT: &str = "ownforge-upgrade";
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    println!("This goes on even if you lose the connection. To see it again: journalctl -u {UNIT}");
    let mut log = cmd("journalctl", &["-f", "-n", "all", "--since", "now", "-o", "cat", "-t", UNIT])
        .spawn()
        .map_err(|e| format!("could not run journalctl: {e}"))?;
    std::thread::sleep(Duration::from_millis(500));
    let result = run(cmd("systemd-run", &["-q", "--collect", "--wait", "--unit", UNIT, "-p", &format!("SyslogIdentifier={UNIT}"), &me.to_string_lossy(), "upgrade-now"]));
    // Let the last lines arrive.
    std::thread::sleep(Duration::from_secs(1));
    let _ = log.kill();
    let _ = log.wait();
    result.map_err(|_| "the upgrade did not succeed; the reason is above".into())
}

pub fn upgrade() -> Res<()> {
    if !exists(&format!("{ETC}/installed")) {
        return Err("ownforge is not installed here".into());
    }
    let old = forgejo_version()?;
    let (from, to) = (numbers(&old)?, numbers(FORGEJO)?);
    if from > to {
        return Err(format!("Forgejo {old} is newer than the {FORGEJO} this ownforge knows. Get a newer ownforge"));
    }
    let _lock = backup::lock()?;
    if from == to {
        install::copy_self()?;
        install::write_units()?;
        refresh_checks()?;
        println!("Forgejo {old} is already current. ownforge is now {}.", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    println!("==> Upgrading Forgejo from {old} to {FORGEJO}");
    let new = install::download_forgejo()?;
    println!("==> Backing up and testing the backup");
    if let Err(e) = backup::backup_now(true).and_then(|_| backup::check_now()) {
        let _ = fs::remove_file(&new);
        return Err(format!("nothing was upgraded: {e}"));
    }

    let saved = TempDir::new(&format!("{STATE}/previous"))?;
    keep(&saved.0)?;
    println!("==> Switching over");
    // Once more with Forgejo stopped, so that going back loses nothing.
    if let Err(e) = backup::backup_now(false) {
        systemctl(&["start", "forgejo"])?;
        return Err(format!("nothing was upgraded: {e}"));
    }
    let switched = install::put_forgejo(&new)
        .and_then(|_| install::copy_self())
        .and_then(|_| install::write_units())
        .and_then(|_| systemctl(&["start", "forgejo"]))
        .and_then(|_| wait_for_start(600));
    if let Err(why) = switched {
        println!("==> That did not work: {why}\n==> Going back to {old}");
        return match go_back(&saved.0) {
            Ok(()) => Err(format!("the upgrade failed and was undone. Forgejo {old} is running again")),
            Err(e) => {
                // Do not throw away the old programs while they may still be needed.
                std::mem::forget(saved);
                Err(format!("the upgrade failed, and going back failed too: {e}\nThe old programs are in {STATE}/previous. The backup was tested; see Restore in the README"))
            }
        };
    }
    refresh_checks()?;
    println!("Upgraded. Forgejo {FORGEJO} is running.");
    Ok(())
}

fn go_back(saved: &str) -> Res<()> {
    systemctl(&["stop", "forgejo"])?;
    // The new version may have changed the database, so the data goes back as well.
    let tmp = TempDir::new(&format!("{STATE}/restore"))?;
    backup::fetch_latest(&tmp.0)?;
    let aside = [(DATA, format!("{DATA}.failed")), ("/etc/forgejo", "/etc/forgejo.failed".to_string())];
    for (p, a) in &aside {
        run(cmd("mv", &["-T", p, a]))?;
        run(cmd("mv", &["-T", &format!("{}{p}", tmp.0), p]))?;
    }
    install::fix_owners()?;
    put_back(saved)?;
    // After repeated crashes systemd refuses to start it until this is cleared.
    systemctl(&["reset-failed", "forgejo"])?;
    systemctl(&["start", "forgejo"])?;
    wait_for_start(120)?;
    refresh_checks()?;
    for (_, a) in &aside {
        fs::remove_dir_all(a).map_err(|e| format!("Forgejo is running, but {a} could not be removed: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::numbers;

    #[test]
    fn versions_compare_as_numbers() {
        assert!(numbers("15.0.9").unwrap() < numbers("15.0.15").unwrap());
        assert!(numbers("9.0.0").unwrap() < numbers("15.0.0").unwrap());
        assert!(numbers("15.0.x").is_err());
        assert!(numbers("").is_err());
    }
}
