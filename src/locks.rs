//! Git's lock files that a power cut left behind.
//!
//! Git makes `main.lock` while it moves the branch `main`. If the power goes at that moment, the
//! file stays, and nobody can push to that branch again. This runs each time Forgejo starts.

use crate::util::Res;
use crate::DATA;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const LONG: Duration = Duration::from_secs(12 * 3600);

/// True only if no process can still own the lock: it is from before this server started, or half
/// a day old. A push over SSH can be running while Forgejo starts, and its lock must stay.
fn is_dead(changed: SystemTime, boot: SystemTime, now: SystemTime) -> bool {
    changed < boot || now.duration_since(changed).is_ok_and(|age| age > LONG)
}

fn boot_time(stat: &str) -> Option<SystemTime> {
    let seconds = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
    Some(UNIX_EPOCH + Duration::from_secs(seconds))
}

/// Every lock file below `dir`. Links are not followed, and the folders that hold only objects are
/// skipped, because there can be very many.
fn find(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        match entry.file_type() {
            Ok(t) if t.is_dir() => {
                let objects = name.len() == 2 && dir.file_name().is_some_and(|d| d == "objects");
                if !objects {
                    find(&path, out);
                }
            }
            Ok(t) if t.is_file() && name.ends_with(".lock") => out.push(path),
            _ => {}
        }
    }
}

pub fn clear() -> Res<()> {
    let stat = fs::read_to_string("/proc/stat").map_err(|e| format!("could not read /proc/stat: {e}"))?;
    let boot = boot_time(&stat).ok_or("could not read when this server started")?;
    let mut locks = Vec::new();
    find(Path::new(&format!("{DATA}/repositories")), &mut locks);
    for path in locks {
        let Ok(changed) = fs::symlink_metadata(&path).and_then(|m| m.modified()) else { continue };
        if is_dead(changed, boot, SystemTime::now()) {
            match fs::remove_file(&path) {
                Ok(()) => println!("Removed a lock that an interrupted push left behind: {}", path.display()),
                Err(e) => eprintln!("could not remove {}: {e}", path.display()),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_locks_without_an_owner_are_dead() {
        let at = |s: u64| UNIX_EPOCH + Duration::from_secs(s);
        let (boot, now) = (at(100_000), at(200_000));
        assert!(is_dead(at(99_999), boot, now), "from before the start");
        assert!(is_dead(at(150_000), boot, now), "half a day old");
        assert!(!is_dead(at(199_990), boot, now), "a push that is running");
        assert!(!is_dead(at(200_500), boot, now), "the clock was set back");
        assert_eq!(boot_time("cpu 1 2\nbtime 1700000000\nx"), Some(at(1_700_000_000)));
        assert!(boot_time("cpu 1 2\n").is_none());
    }
}
