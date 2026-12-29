//! Running system programs and writing files.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub type Res<T> = Result<T, String>;

/// A command from separate arguments. Nothing goes through a shell.
pub fn cmd(program: &str, args: &[&str]) -> Command {
    let mut c = Command::new(program);
    c.args(args);
    c
}

/// The same, run as the unprivileged `git` user.
pub fn as_git(args: &[&str]) -> Command {
    let mut c = cmd("runuser", &["-u", "git", "--"]);
    c.args(args)
        .env("HOME", crate::DATA)
        .env("USER", "git")
        .current_dir("/");
    c
}

fn name(c: &Command) -> String {
    c.get_program().to_string_lossy().into_owned()
}

/// Run, showing the program's own output, and fail if it fails.
pub fn run(mut c: Command) -> Res<()> {
    let n = name(&c);
    let status = c
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("could not start {n}: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{n} failed ({status})"))
    }
}

/// Run quietly and return standard output. Errors include standard error.
pub fn output(mut c: Command) -> Res<String> {
    let n = name(&c);
    let o = c
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not start {n}: {e}"))?;
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        return Err(format!("{n} failed ({}): {}", o.status, err.trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Runs this program again as a service of its own, so that a lost connection cannot stop it halfway.
pub fn in_service(unit: &str, args: &[&str]) -> Res<()> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    println!("This goes on even if you lose the connection. To see it again: journalctl -u {unit}");
    let mut log = cmd("journalctl", &["-f", "-n", "all", "--since", "now", "-o", "cat", "-t", unit])
        .spawn()
        .map_err(|e| format!("could not run journalctl: {e}"))?;
    std::thread::sleep(Duration::from_millis(500));
    let mut c = cmd("systemd-run", &["-q", "--collect", "--wait", "--unit", unit, "-p", &format!("SyslogIdentifier={unit}"), &me.to_string_lossy()]);
    c.args(args);
    let result = run(c);
    // Let the last lines arrive.
    std::thread::sleep(Duration::from_secs(1));
    let _ = log.kill();
    let _ = log.wait();
    result
}

/// Write a file with exact permissions, replacing any old one in a single step.
pub fn write_file(path: &str, mode: u32, text: &str) -> Res<()> {
    let tmp = format!("{path}.new");
    let fail = |e: std::io::Error| format!("could not write {path}: {e}");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .map_err(fail)?;
    f.write_all(text.as_bytes()).map_err(fail)?;
    f.set_permissions(fs::Permissions::from_mode(mode)).map_err(fail)?;
    f.sync_all().map_err(fail)?;
    fs::rename(&tmp, path).map_err(fail)
}

pub fn make_dir(path: &str, mode: u32) -> Res<()> {
    fs::create_dir_all(path)
        .and_then(|_| fs::set_permissions(path, fs::Permissions::from_mode(mode)))
        .map_err(|e| format!("could not create {path}: {e}"))
}

pub fn exists(path: &str) -> bool {
    Path::new(path).exists()
}

/// A folder that is removed again when it goes out of scope.
pub struct TempDir(pub String);

impl TempDir {
    pub fn new(path: &str) -> Res<Self> {
        if exists(path) {
            fs::remove_dir_all(path).map_err(|e| format!("could not clear {path}: {e}"))?;
        }
        make_dir(path, 0o711)?;
        Ok(TempDir(path.to_string()))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
