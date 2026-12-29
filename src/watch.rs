//! Finding problems and telling the owner about them.
//!
//! This looks at results, such as how old the last backup is, instead of waiting for a failing
//! job to report itself. A job that was killed or never started is noticed too.

use crate::ci::{ask_secret, current_problem};
use crate::config::Config;
use crate::install::healthy;
use crate::json::Json;
use crate::util::*;
use crate::{backup, update, DATA, ETC, STATE};
use std::fs;
use std::io::{stdin, IsTerminal, Write};
use std::process::{Command, Stdio};
use std::time::SystemTime;

const HOUR: u64 = 3600;

/// Seconds since a file was last written.
fn age(path: &str) -> Option<u64> {
    let t = fs::metadata(path).ok()?.modified().ok()?;
    Some(SystemTime::now().duration_since(t).map(|d| d.as_secs()).unwrap_or(0))
}

fn failed(unit: &str) -> bool {
    output(cmd("systemctl", &["is-failed", unit])).is_ok()
}

/// What was seen, kept apart from the judgement so that the judgement can be tested.
#[derive(Default)]
struct Seen {
    forgejo_down: bool,
    https_down: bool,
    backup_failed: bool,
    backup_age: u64,
    test_failed: bool,
    test_age: u64,
    disk_percent: u64,
    checks_down: bool,
    checks_problem_age: Option<u64>,
}

/// Fixed texts, because they may go to an outside service: no names, paths or error details.
fn judge(s: &Seen) -> Vec<&'static str> {
    let list = [
        (s.forgejo_down, "Forgejo is not running"),
        (s.https_down, "HTTPS (Caddy) is not running"),
        (s.backup_failed, "the last backup failed"),
        (!s.backup_failed && s.backup_age > 30 * HOUR, "there has been no backup for more than 30 hours"),
        (s.test_failed, "the backup test failed, so the backup may be unusable"),
        (!s.test_failed && s.test_age > 9 * 24 * HOUR, "the backup has not been tested for more than 9 days"),
        (s.disk_percent >= 90, "the disk is at least 90% full"),
        (s.checks_down, "the service that starts machines for checks is not running"),
        (s.checks_problem_age.is_some_and(|a| a > HOUR / 2), "machines for checks cannot be started or deleted"),
    ];
    list.iter().filter(|(bad, _)| *bad).map(|(_, text)| *text).collect()
}

pub fn problems() -> Vec<&'static str> {
    // Forgejo is stopped on purpose during a backup or upgrade.
    let busy = backup::lock().is_err();
    let since_install = age(&format!("{ETC}/installed")).unwrap_or(0);
    let last_test = fs::read_to_string(format!("{STATE}/last-check")).unwrap_or_default();
    let disk = output(cmd("df", &["--output=pcent", DATA])).unwrap_or_default();
    let ci = exists(&format!("{ETC}/ci.conf")) && output(cmd("systemctl", &["is-enabled", "repo-sovereign-ci"])).is_ok();
    judge(&Seen {
        forgejo_down: !busy && !healthy(),
        https_down: output(cmd("systemctl", &["is-active", "caddy"])).is_err(),
        backup_failed: failed("repo-sovereign-backup"),
        backup_age: age(&format!("{STATE}/last-backup")).unwrap_or(since_install),
        test_failed: failed("repo-sovereign-check") || last_test.contains("FAILED"),
        test_age: age(&format!("{STATE}/last-check")).unwrap_or(since_install),
        disk_percent: disk.lines().last().and_then(|l| l.trim().trim_end_matches('%').parse().ok()).unwrap_or(0),
        checks_down: ci && output(cmd("systemctl", &["is-active", "repo-sovereign-ci"])).is_err(),
        checks_problem_age: if ci { current_problem().and(age(&format!("{STATE}/ci-problem"))) } else { None },
    })
}

fn check_url(u: &str) -> Res<()> {
    let local = u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:");
    if !(u.starts_with("https://") || local) || u.bytes().any(|b| b <= b' ' || b == b'"' || b == b'\\' || b > b'~') {
        return Err("the address must be a plain https:// address".into());
    }
    Ok(())
}

fn body(url: &str, text: &str) -> (&'static str, String) {
    let host = url.split('/').nth(2).unwrap_or("");
    let json = |k: &str| ("application/json", Json::obj([(k, Json::Str(text.into()))]).to_compact_string());
    match host {
        "discord.com" | "discordapp.com" => json("content"),
        "hooks.slack.com" => json("text"),
        _ => ("text/plain", text.to_string()),
    }
}

/// The address is often a secret, so it goes to curl on standard input.
fn send(url: &str, text: Option<&str>) -> Res<()> {
    check_url(url)?;
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    let mut conf = format!("url = \"{url}\"\n");
    if let Some(t) = text {
        let (kind, data) = body(url, t);
        conf += &format!("header = \"Content-Type: {kind}\"\ndata-raw = \"{}\"\n", quote(&data));
    }
    let fail = |e: std::io::Error| format!("could not run curl: {e}");
    let mut child = Command::new("curl")
        .args(["-fsS", "-m", "20", "--retry", "2", "-o", "/dev/null", "-K", "-"])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(fail)?;
    child.stdin.take().expect("piped").write_all(conf.as_bytes()).map_err(fail)?;
    let o = child.wait_with_output().map_err(fail)?;
    if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
}

/// The message to send, if any. `told` is what the owner was last told, `hours` how long ago.
fn message(domain: &str, told: &[String], now: &[&str], hours: u64) -> Option<String> {
    let list = now.join("; ");
    let new = now.iter().any(|p| !told.iter().any(|t| t == p));
    let gone = told.iter().any(|t| !now.contains(&t.as_str()));
    if now.is_empty() {
        gone.then(|| format!("{domain}: all problems are solved."))
    } else if new || gone {
        Some(format!("{domain}: {list}. Run: repo-sovereign status"))
    } else {
        (hours >= 24).then(|| format!("{domain}: still a problem: {list}. Run: repo-sovereign status"))
    }
}

pub fn watch() -> Res<()> {
    let read = |n: &str| fs::read_to_string(format!("{ETC}/{n}")).ok().map(|t| t.trim().to_string());
    let conf = Config::parse(&read("repo-sovereign.conf").ok_or("repo-sovereign is not installed")?)?;
    if let Err(e) = backup::recover() {
        eprintln!("repo-sovereign: {e}");
    }
    let mut now = problems();
    if now.contains(&"Forgejo is not running") {
        // Give a restart time to finish.
        std::thread::sleep(std::time::Duration::from_secs(30));
        now = problems();
    }
    let told_path = format!("{STATE}/told");
    let told: Vec<String> = fs::read_to_string(&told_path).unwrap_or_default().lines().map(String::from).collect();
    let mut result = Ok(());
    if let Some(url) = read("alert-url") {
        if let Some(m) = message(&conf.domain, &told, &now, age(&told_path).unwrap_or(0) / HOUR) {
            // Written down only once it was delivered, so a failed message is tried again.
            result = send(&url, Some(&m)).and_then(|_| write_file(&told_path, 0o600, &now.join("\n")));
        }
    }
    if let (Some(url), Some(v)) = (read("alert-url"), update::available()) {
        // Once per version. It is not a problem of this server, so the heartbeat goes on.
        let path = format!("{STATE}/told-version");
        if fs::read_to_string(&path).unwrap_or_default() != v {
            let m = format!("{}: repo-sovereign {v} is out. What is new, and how to upgrade: {}", conf.domain, update::PAGE);
            result = result.and(send(&url, Some(&m)).and_then(|_| write_file(&path, 0o600, &v)));
        }
    }
    if let (true, Some(url)) = (now.is_empty(), read("heartbeat-url")) {
        result = result.and(send(&url, None));
    }
    result.map_err(|e| format!("could not send: {e}"))
}

pub fn setup(alert_file: Option<String>, heartbeat_file: Option<String>) -> Res<()> {
    let conf = fs::read_to_string(format!("{ETC}/repo-sovereign.conf")).map_err(|_| "run repo-sovereign install first")?;
    let domain = Config::parse(&conf)?.domain;
    let from = |f: String| fs::read_to_string(&f).map(|t| t.trim().to_string()).map_err(|e| format!("could not read {f}: {e}"));
    let (alert, heartbeat) = if alert_file.is_some() || heartbeat_file.is_some() {
        (alert_file.map(from).transpose()?.unwrap_or_default(), heartbeat_file.map(from).transpose()?.unwrap_or_default())
    } else if stdin().is_terminal() {
        println!("Two addresses, each optional. Press Enter to skip one. Neither is shown as you paste.\n");
        println!("1. Alerts: where to send a message when something is wrong. This can be an ntfy topic");
        println!("   (https://ntfy.sh/a-long-random-name), or a Discord or Slack webhook.");
        let a = ask_secret("Alert address:")?;
        println!("\n2. Heartbeat: an address to call every 10 minutes while all is well, from a service such");
        println!("   as healthchecks.io. It warns you when the calls stop, even if this server is gone.");
        (a, ask_secret("Heartbeat address:")?)
    } else {
        return Err("--alert-url-file or --heartbeat-url-file is required when there is no terminal to ask in".into());
    };
    if alert.is_empty() && heartbeat.is_empty() {
        return Err("no address was given; nothing was changed".into());
    }
    if !alert.is_empty() {
        send(&alert, Some(&format!("{domain}: this is a test. Alerts work."))).map_err(|e| format!("the test alert failed: {e}"))?;
        println!("A test alert was sent. Check that it arrived.");
    }
    if !heartbeat.is_empty() {
        send(&heartbeat, None).map_err(|e| format!("the heartbeat failed: {e}"))?;
        println!("The heartbeat address answered. Set it to expect a call every 10 minutes.");
    }
    for (name, url) in [("alert-url", &alert), ("heartbeat-url", &heartbeat)] {
        let path = format!("{ETC}/{name}");
        if url.is_empty() {
            let _ = fs::remove_file(path);
        } else {
            write_file(&path, 0o600, url)?;
        }
    }
    run(cmd("systemctl", &["enable", "-q", "--now", "repo-sovereign-watch.timer"]))?;
    println!("Alerts are on. Messages name {domain} and the kind of problem, nothing else.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthy_is_silent_and_each_problem_is_seen() {
        assert!(judge(&Seen { backup_age: 25 * HOUR, test_age: 8 * 24 * HOUR, disk_percent: 89, checks_problem_age: Some(60), ..Seen::default() }).is_empty());
        let bad = [
            Seen { forgejo_down: true, ..Seen::default() },
            Seen { https_down: true, ..Seen::default() },
            Seen { backup_failed: true, backup_age: 99 * HOUR, ..Seen::default() },
            Seen { backup_age: 31 * HOUR, ..Seen::default() },
            Seen { test_failed: true, ..Seen::default() },
            Seen { test_age: 10 * 24 * HOUR, ..Seen::default() },
            Seen { disk_percent: 90, ..Seen::default() },
            Seen { checks_down: true, ..Seen::default() },
            Seen { checks_problem_age: Some(HOUR), ..Seen::default() },
        ];
        for (i, s) in bad.iter().enumerate() {
            assert_eq!(judge(s).len(), 1, "{i}");
        }
    }

    #[test]
    fn messages_only_when_something_changes() {
        let m = |told: &[&str], now: &[&str], h| message("d", &told.iter().map(|s| s.to_string()).collect::<Vec<_>>(), now, h);
        assert_eq!(m(&[], &[], 99), None);
        assert!(m(&[], &["a"], 0).unwrap().contains("d: a."));
        assert_eq!(m(&["a"], &["a"], 23), None);
        assert!(m(&["a"], &["a"], 24).unwrap().contains("still"));
        assert!(m(&["a"], &["a", "b"], 0).unwrap().contains("a; b"));
        assert!(m(&["a", "b"], &["b"], 0).is_some());
        assert!(m(&["a"], &[], 0).unwrap().contains("solved"));
    }

    #[test]
    fn addresses_and_formats() {
        for bad in ["", "http://example.com/x", "https://a b", "https://a\"\nurl = \"file:///etc/passwd", "file:///etc/passwd"] {
            assert!(check_url(bad).is_err(), "{bad:?}");
        }
        assert!(check_url("https://ntfy.sh/abc?x=1").is_ok());
        assert_eq!(body("https://discord.com/api/webhooks/1/x", "a\"b").1, r#"{"content":"a\"b"}"#);
        assert_eq!(body("https://hooks.slack.com/x", "a").1, r#"{"text":"a"}"#);
        assert_eq!(body("https://discord.com.evil.example/x", "a").1, "a");
    }
}
