//! Checks: one fresh machine for each waiting job, deleted when the job is done.
//!
//! A machine's name says which job and runner it is for and when it was started. Nothing else has
//! to be remembered to clean up, so a crash or restart cannot leave a machine behind.

use crate::cloud::{request, Cloud, Ubicloud};
use crate::config::check_domain;
use crate::install::{wait_healthy, BIN, INI};
use crate::json::Json;
use crate::util::*;
use crate::{ETC, STATE};
use std::collections::HashMap;
use std::fs;
use std::io::{stdin, stdout, BufRead, IsTerminal, Write};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RUNNER: &str = "12.13.3";
const RUNNER_AMD64: &str = "7f3cce915b922e6567272bf706d35c3b9cec6b69ed4d27340ace5cf52abdeefe";
const RUNNER_ARM64: &str = "b8e844e0743eaa398ac875f3077223f14d07bd9dbe6ff08792bf2fd330ea9111";
const FORGEJO_API: &str = "http://127.0.0.1:3000/api/v1/admin/actions/runners";
const UBICLOUD_API: &str = "https://api.ubicloud.com";
const ACCOUNT: &str = "repo-sovereign-ci";

/// A machine gets this long to take its job.
const START_SECONDS: u64 = 600;
/// A job must be missing from Forgejo's list for this long before its machine is deleted, unless
/// Forgejo has already removed the runner.
const OVER_SECONDS: u64 = 30;
/// A job whose machines keep failing is given up after this many.
const TRIES: usize = 3;

#[derive(Debug, Clone)]
struct Conf {
    forge: String,
    domain: String,
    label: String,
    max_machines: usize,
    max_minutes_per_day: u64,
    job_minutes: u64,
}

type Pairs = HashMap<String, String>;

fn parse_pairs(text: &str) -> Pairs {
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect()
}

fn word(p: &Pairs, k: &str) -> Res<String> {
    let v = p.get(k).ok_or(format!("{k} is missing"))?;
    let ok = !v.is_empty() && v.len() <= 100 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    if ok { Ok(v.clone()) } else { Err(format!("{k} may hold only letters, digits, '-', '_' and '.'")) }
}

fn number(p: &Pairs, k: &str, max: u64) -> Res<u64> {
    let n: u64 = word(p, k)?.parse().map_err(|_| format!("{k} must be a number"))?;
    if (1..=max).contains(&n) { Ok(n) } else { Err(format!("{k} must be from 1 to {max}")) }
}

fn read_conf(p: &Pairs) -> Res<Conf> {
    let c = Conf {
        forge: word(p, "forge")?,
        domain: check_domain(p.get("domain").ok_or("domain is missing")?)?,
        label: word(p, "label")?,
        max_machines: number(p, "max_machines", 50)? as usize,
        max_minutes_per_day: number(p, "max_minutes_per_day", 100_000)?,
        job_minutes: number(p, "job_minutes", 1440)?,
    };
    if c.max_minutes_per_day < c.job_minutes {
        return Err("max_minutes_per_day is smaller than job_minutes, so no job could start".into());
    }
    Ok(c)
}

fn read_cloud(p: &Pairs, token: &str) -> Res<Ubicloud> {
    let api = p.get("api").ok_or("api is missing")?.clone();
    if !(api.starts_with("https://") || api.starts_with("http://127.0.0.1:")) || api.contains(['"', ' ', '@']) {
        return Err("the cloud address must start with https://".into());
    }
    if token.is_empty() || token.contains(char::is_whitespace) {
        return Err("the token file must hold one token".into());
    }
    Ok(Ubicloud {
        api,
        project: word(p, "project")?,
        location: word(p, "location")?,
        size: word(p, "size")?,
        token: token.into(),
        public_key: p.get("public_key").cloned().unwrap_or_default(),
    })
}

fn load() -> Res<(Conf, Ubicloud)> {
    let read = |n: &str| fs::read_to_string(format!("{ETC}/{n}")).map_err(|e| format!("could not read {ETC}/{n}: {e}"));
    let p = parse_pairs(&read("ci.conf")?);
    Ok((read_conf(&p)?, read_cloud(&p, read("ci-token")?.trim())?))
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq)]
struct Job {
    id: u64,
    attempt: u64,
    handle: String,
    waiting: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Machine {
    runner: u64,
    job: u64,
    attempt: u64,
    started: u64,
}

impl Machine {
    fn name(&self, forge: &str) -> String {
        format!("rs-{forge}-{}-{}-{}-{}", self.runner, self.job, self.attempt, self.started)
    }

    /// Only exact names of this forge are recognised, so nothing else is ever deleted.
    fn parse(name: &str, forge: &str) -> Option<Self> {
        let rest = name.strip_prefix("rs-")?.strip_prefix(forge)?.strip_prefix('-')?;
        let n: Vec<u64> = rest.split('-').map(|x| x.parse().ok()).collect::<Option<_>>()?;
        let [runner, job, attempt, started] = n[..] else { return None };
        let m = Machine { runner, job, attempt, started };
        (m.name(forge) == name).then_some(m)
    }
}

/// What has been started, so the daily limit survives restarts. A machine is written down
/// before it is created and counts in full until it is known to be deleted.
#[derive(Debug, Default)]
struct Ledger(Vec<(Machine, Option<u64>)>);

impl Ledger {
    fn parse(text: &str, forge: &str) -> Res<Self> {
        let mut out = Vec::new();
        for l in text.lines() {
            let bad = || format!("the CI ledger has a bad line: {l}");
            let (n, end) = l.split_once(' ').ok_or_else(bad)?;
            let end = if end == "-" { None } else { Some(end.parse().map_err(|_| bad())?) };
            // Lines from an earlier setup belong to another forge name.
            if let Some(m) = Machine::parse(n, forge) {
                out.push((m, end));
            }
        }
        Ok(Ledger(out))
    }

    fn render(&self, forge: &str) -> String {
        self.0
            .iter()
            .map(|(m, e)| format!("{} {}\n", m.name(forge), e.map_or("-".into(), |e| e.to_string())))
            .collect()
    }

    fn minutes_today(&self, now: u64, job_minutes: u64) -> u64 {
        self.0
            .iter()
            .filter(|(m, end)| m.started / 86400 == now / 86400 || end.is_none())
            .map(|(m, end)| end.map_or(job_minutes, |e| e.saturating_sub(m.started).div_ceil(60)))
            .sum()
    }

    fn tries(&self, j: &Job) -> usize {
        self.0.iter().filter(|(m, _)| m.job == j.id && m.attempt == j.attempt).count()
    }

    fn end(&mut self, m: &Machine, at: u64) {
        for e in self.0.iter_mut().filter(|(x, end)| x == m && end.is_none()) {
            e.1 = Some(at);
        }
        self.0.retain(|(m, end)| end.is_none() || m.started + 3 * 86400 > at);
    }
}

/// Which waiting jobs get a machine now.
fn choose<'a>(c: &Conf, jobs: &'a [Job], running: &[Machine], ledger: &Ledger, now: u64) -> Vec<&'a Job> {
    let mut minutes = ledger.minutes_today(now, c.job_minutes);
    let mut out = Vec::new();
    for j in jobs {
        if running.len() + out.len() >= c.max_machines || minutes + c.job_minutes > c.max_minutes_per_day {
            break;
        }
        let has = running.iter().any(|m| m.job == j.id && m.attempt == j.attempt);
        if j.waiting && !has && ledger.tries(j) < TRIES {
            minutes += c.job_minutes;
            out.push(j);
        }
    }
    out
}

/// Why a machine should be deleted, if it should. `job` is its job in Forgejo's list, which holds
/// every waiting and running job; `over` is how long it has been missing from that list.
fn finished(c: &Conf, m: &Machine, job: Option<&Job>, over: u64, gone: bool, now: u64) -> Option<&'static str> {
    let age = now.saturating_sub(m.started);
    match job {
        _ if age > c.job_minutes * 60 => Some("time limit"),
        Some(j) if j.waiting && age > START_SECONDS => Some("did not start"),
        Some(_) => None,
        None if gone || over > OVER_SECONDS => Some("job over"),
        None => None,
    }
}

/// Runs as root on the new machine. Ubicloud takes at most 2000 characters.
fn script(c: &Conf, uuid: &str, token: &str, handle: &str) -> Res<String> {
    let plain = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:=+/".contains(&b));
    if ![uuid, token, handle].iter().all(|s| plain(s)) {
        return Err("Forgejo sent an unexpected runner token or job handle".into());
    }
    let s = format!(
        r#"exec >/var/log/repo-sovereign.log 2>&1
shutdown -P +{mins}
trap 'shutdown -P now' EXIT
set -e
export DEBIAN_FRONTEND=noninteractive
A="apt-get -qq -o DPkg::Lock::Timeout=300"
for i in 1 2 3 4 5; do $A update && $A install -y ca-certificates curl docker.io git jq nodejs unzip zstd && break; sleep 5; done
a=$(dpkg --print-architecture)
case $a in amd64) h={amd};; arm64) h={arm};; esac
f=/usr/local/bin/forgejo-runner
curl -fsSL --retry 5 -o $f https://code.forgejo.org/forgejo/runner/releases/download/v{v}/forgejo-runner-{v}-linux-$a
echo "$h  $f" | sha256sum -c
chmod 755 $f
useradd -m -s /bin/bash -G docker ci
echo 'ci ALL=(ALL) NOPASSWD:ALL' >/etc/sudoers.d/ci
cd /home/ci
printf %s {token} >t
chown ci t
chmod 600 t
sudo -u ci -H $f one-job --url https://{domain}/ --uuid {uuid} --token-url file:/home/ci/t --label {label}:host --handle {handle} --wait
"#,
        mins = c.job_minutes, amd = RUNNER_AMD64, arm = RUNNER_ARM64, v = RUNNER, domain = c.domain, label = c.label,
    );
    if s.len() > 2000 { Err("the start-up script is too long".into()) } else { Ok(s) }
}

struct Forgejo(String);

impl Forgejo {
    fn call(&self, method: &str, rest: &str, body: Option<&Json>) -> Res<Option<Json>> {
        request(method, &format!("{FORGEJO_API}{rest}"), &format!("token {}", self.0), body)
    }

    fn jobs(&self, label: &str) -> Res<Vec<Job>> {
        let list = self.call("GET", &format!("/jobs?labels={label}"), None)?.ok_or("Forgejo has no job list")?;
        let mut out = Vec::new();
        for j in list.as_array().unwrap_or(&[]) {
            let text = |k: &str| j.get(k).and_then(|v| v.as_str());
            let num = |k: &str| j.get(k).and_then(|v| v.as_u64());
            let labels = j.get("runs_on").and_then(|v| v.as_array()).unwrap_or(&[]);
            let ours = labels.len() == 1 && labels[0].as_str() == Some(label);
            if let (true, Some(s), Some(id), Some(attempt), Some(h)) = (ours, text("status"), num("id"), num("attempt"), text("handle")) {
                out.push(Job { id, attempt, handle: h.into(), waiting: s == "waiting" });
            }
        }
        out.sort_by_key(|j| j.id);
        Ok(out)
    }

    /// Forgejo deletes a one-job runner once its job is over.
    fn is_gone(&self, id: u64) -> bool {
        matches!(self.call("GET", &format!("/{id}"), None), Ok(None))
    }

    fn register(&self, name: &str) -> Res<(u64, String, String)> {
        let body = Json::obj([("name", Json::Str(name.into())), ("ephemeral", Json::Bool(true))]);
        let r = self.call("POST", "", Some(&body))?.ok_or("Forgejo cannot register runners")?;
        let text = |k: &str| r.get(k).and_then(|v| v.as_str()).map(String::from);
        match (r.get("id").and_then(|v| v.as_u64()), text("uuid"), text("token")) {
            (Some(i), Some(u), Some(t)) => Ok((i, u, t)),
            _ => Err("Forgejo's answer to registering a runner was incomplete".into()),
        }
    }

    fn unregister(&self, id: u64) {
        let _ = self.call("DELETE", &format!("/{id}"), None);
    }
}

/// The latest problem, for `repo-sovereign status`. Empty when the last round went well.
fn note_problem(text: &str) {
    let _ = write_file(&format!("{STATE}/ci-problem"), 0o600, text);
}

pub fn current_problem() -> Option<String> {
    fs::read_to_string(format!("{STATE}/ci-problem")).ok().filter(|t| !t.is_empty())
}

fn ledger_path() -> String {
    format!("{STATE}/ci-ledger")
}

/// A ledger that cannot be read is an error, because without it the daily limit is unknown.
fn read_ledger(forge: &str) -> Res<Ledger> {
    match fs::read_to_string(ledger_path()) {
        Ok(t) => Ledger::parse(&t, forge),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Err(e) => Err(format!("could not read the CI ledger: {e}")),
    }
}

fn save(l: &Ledger, forge: &str) -> Res<()> {
    write_file(&ledger_path(), 0o600, &l.render(forge))
}

/// The provider answered and said no, for example because of billing. A lost answer or a fault on
/// its side does not count, because a machine may exist then.
fn refused(error: &str) -> bool {
    // The text is "METHOD URL: CODE BODY". Only the code counts, never what the body says.
    let code = error.split(": ").nth(1).and_then(|p| p.split(' ').next()).unwrap_or("");
    code.len() == 3 && code.starts_with('4') && code.bytes().all(|b| b.is_ascii_digit())
}

fn tick(c: &Conf, cloud: &dyn Cloud, f: &Forgejo, missing: &mut HashMap<u64, u64>) -> Res<()> {
    let names = cloud.list()?;
    let mut running: Vec<Machine> = names.iter().filter_map(|n| Machine::parse(n, &c.forge)).collect();
    let mut ledger = read_ledger(&c.forge);
    let t = now();

    // Clean up first, even when the ledger is broken. While Forgejo does not answer, only the
    // time limit applies.
    let jobs = f.jobs(&c.label);
    let mut problem = None;
    running.retain(|m| {
        let why = match &jobs {
            Ok(list) => {
                let job = list.iter().find(|j| j.id == m.job && j.attempt == m.attempt);
                let since = if job.is_none() { *missing.entry(m.runner).or_insert(t) } else { t };
                finished(c, m, job, t - since, job.is_none() && f.is_gone(m.runner), t)
            }
            Err(_) => (t.saturating_sub(m.started) > c.job_minutes * 60).then_some("time limit"),
        };
        let Some(why) = why else { return true };
        let name = m.name(&c.forge);
        match cloud.delete(&name) {
            Ok(()) => {
                println!("deleted {name}: {why}");
                f.unregister(m.runner);
                missing.remove(&m.runner);
                if let Ok(l) = &mut ledger { l.end(m, now()); }
                false
            }
            Err(e) => { problem = Some(e); true }
        }
    });
    let mut ledger = ledger?;
    // Machines that vanished some other way are over too.
    let open: Vec<Machine> = ledger.0.iter().filter(|(m, e)| e.is_none() && !running.contains(m)).map(|(m, _)| m.clone()).collect();
    for m in open.iter().filter(|m| t > m.started + 120) {
        ledger.end(m, t);
    }
    save(&ledger, &c.forge)?;
    if let Some(e) = problem { return Err(e); }

    let jobs = jobs?;
    for j in choose(c, &jobs, &running, &ledger, now()) {
        let (runner, uuid, token) = f.register(&format!("job {}", j.id))?;
        let m = Machine { runner, job: j.id, attempt: j.attempt, started: now() };
        let name = m.name(&c.forge);
        let made = script(c, &uuid, &token, &j.handle).and_then(|s| {
            ledger.0.push((m.clone(), None));
            save(&ledger, &c.forge)?;
            cloud.create(&name, &s)
        });
        if let Err(e) = made {
            f.unregister(runner);
            // The request may have worked even though the answer was lost. If this delete fails
            // too, the next round finds the machine with its runner gone and deletes it.
            let deleted = cloud.delete(&name).is_ok();
            if refused(&e) {
                // There never was a machine, so it costs no minutes and is not a failed try.
                ledger.0.retain(|(x, _)| *x != m);
            } else if deleted {
                ledger.end(&m, now());
            }
            save(&ledger, &c.forge)?;
            return Err(format!("could not start a machine for job {}: {e}", j.id));
        }
        println!("started {name}");
    }
    Ok(())
}

pub fn run_forever() -> Res<()> {
    let (c, cloud) = load()?;
    let f = Forgejo(fs::read_to_string(format!("{ETC}/ci-forgejo-token")).map_err(|e| e.to_string())?.trim().into());
    let mut missing = HashMap::new();
    let (mut last, mut wait) = (String::new(), 5);
    note_problem("");
    loop {
        match tick(&c, &cloud, &f, &mut missing) {
            Ok(()) => {
                if !last.is_empty() { note_problem(""); }
                last.clear();
                wait = 5;
            }
            Err(e) => {
                if e != last {
                    eprintln!("repo-sovereign: {e}");
                    // The file keeps its date while the problem lasts.
                    if last.is_empty() { note_problem(&e); }
                }
                last = e;
                wait = (wait * 2).min(60);
            }
        }
        sleep(Duration::from_secs(wait));
    }
}

const UNIT: &str = "[Unit]
Description=Start a machine for each waiting Forgejo job
After=forgejo.service network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/bin/repo-sovereign ci-run
Restart=always
RestartSec=10
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/repo-sovereign

[Install]
WantedBy=multi-user.target
";

pub fn ask(question: &str) -> Res<String> {
    print!("{question}");
    stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    stdin().lock().read_line(&mut line).map_err(|e| e.to_string())?;
    Ok(line.trim().to_string())
}

/// Asks without showing the answer. systemd's own prompt also puts the terminal right after Ctrl-C.
pub fn ask_secret(question: &str) -> Res<String> {
    let o = Command::new("systemd-ask-password")
        .args(["--timeout=0", question])
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("could not ask: {e}"))?;
    if !o.status.success() {
        return Err("cancelled; nothing was changed".into());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Returns a token that Ubicloud accepts, from a file or by walking the user through making one.
fn get_token(p: &Pairs, file: Option<String>) -> Res<String> {
    let test = |t: &str| -> Res<()> {
        let list = read_cloud(p, t)?.list();
        let n = list.map_err(|e| if e.contains(": 401 ") { "Ubicloud does not accept this token".into() } else { e })?.len();
        println!("    Ubicloud accepts the token. Machines in this project and location: {n}");
        Ok(())
    };
    if let Some(f) = file {
        let t = fs::read_to_string(&f).map_err(|e| format!("could not read {f}: {e}"))?.trim().to_string();
        return test(&t).map(|_| t);
    }
    if !stdin().is_terminal() {
        return Err("--token-file is required when there is no terminal to ask in".into());
    }
    println!("\nrepo-sovereign needs a Ubicloud access token for this project:\n");
    if p["api"] == UBICLOUD_API {
        println!("  1. Open https://console.ubicloud.com/project/{}/token", p["project"]);
    } else {
        println!("  1. Open the Tokens page of your project");
    }
    println!("  2. Click Create Token, and copy the new token");
    println!("  3. Paste it here. It is not shown, only a dot for each character\n");
    for left in (0..3).rev() {
        let t = ask_secret("Token:")?;
        match test(&t) {
            Ok(()) => return Ok(t),
            Err(e) if left > 0 => println!("    That did not work: {e}\n    Try again, or press Ctrl-C to stop."),
            Err(e) => return Err(e),
        }
    }
    unreachable!("the last try returns")
}

pub fn setup(options: &[(&str, String)], token_file: Option<String>) -> Res<()> {
    if !exists(&format!("{ETC}/installed")) {
        return Err("run repo-sovereign install first".into());
    }
    let main = parse_pairs(&fs::read_to_string(format!("{ETC}/repo-sovereign.conf")).map_err(|e| e.to_string())?);
    let mut p: Pairs = options.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    if p["project"].is_empty() && stdin().is_terminal() {
        println!("Use a Ubicloud project that holds nothing else. Its ID starts with pj and is in the");
        println!("address of the project's page.\n");
        p.insert("project".into(), ask("Project ID: ")?);
    }
    p.insert("domain".into(), main.get("domain").cloned().unwrap_or_default());
    let id = fs::read_to_string("/proc/sys/kernel/random/uuid").map_err(|e| e.to_string())?;
    // Keep the forge's name when setting up again, so today's minutes still count.
    let old = fs::read_to_string(format!("{ETC}/ci.conf")).ok().map(|t| parse_pairs(&t));
    let forge = old.as_ref().and_then(|o| o.get("forge").cloned());
    p.insert("forge".into(), forge.unwrap_or(id[..8].to_string()));

    let dir = TempDir::new(&format!("{STATE}/key"))?;
    let key = format!("{}/k", dir.0);
    output(cmd("ssh-keygen", &["-q", "-t", "ed25519", "-N", "", "-C", "nobody", "-f", &key]))?;
    p.insert("public_key".into(), fs::read_to_string(format!("{key}.pub")).map_err(|e| e.to_string())?.trim().into());
    drop(dir);

    read_conf(&p)?;
    word(&p, "project")?;
    println!("==> Checking Ubicloud");
    let token = get_token(&p, token_file)?;

    // Only now is anything changed.
    if let Some(old) = old {
        // The old token may have been deleted, which is a good reason to run this again.
        if ["api", "project", "location"].iter().all(|k| old.get(*k) == p.get(*k)) {
            write_file(&format!("{ETC}/ci-token"), 0o600, &token)?;
        }
        stop().map_err(|e| format!("could not clean up the earlier setup: {e}"))?;
    }

    println!("==> Turning on Actions in Forgejo");
    let ini = fs::read_to_string(INI).map_err(|e| e.to_string())?;
    if let Some((before, after)) = ini.split_once("[actions]") {
        let after = after.replacen("ENABLED = false", "ENABLED = true", 1);
        write_file(INI, 0o640, &format!("{before}[actions]{after}"))?;
        run(cmd("chown", &["root:git", INI]))?;
    } else {
        return Err(format!("{INI} has no [actions] section"));
    }
    run(cmd("systemctl", &["restart", "forgejo"]))?;
    wait_healthy()?;

    let users = output(as_git(&[BIN, "--config", INI, "admin", "user", "list"]))?;
    if !users.split_whitespace().any(|w| w == ACCOUNT) {
        let email = format!("{ACCOUNT}@noreply.{}", p["domain"]);
        output(as_git(&[BIN, "--config", INI, "admin", "user", "create", "--admin", "--username", ACCOUNT,
            "--email", &email, "--random-password", "--must-change-password=false"]))?;
    }
    let forgejo = output(as_git(&[BIN, "--config", INI, "admin", "user", "generate-access-token", "--username", ACCOUNT,
        "--token-name", &format!("ci-{}", now()), "--scopes", "write:admin", "--raw"]))?;
    let forgejo = forgejo.lines().last().unwrap_or("").trim();

    write_file(&format!("{ETC}/ci-forgejo-token"), 0o600, forgejo)?;
    write_file(&format!("{ETC}/ci-token"), 0o600, &token)?;
    let mut lines: Vec<String> = p.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
    lines.sort();
    write_file(&format!("{ETC}/ci.conf"), 0o600, &lines.concat())?;
    write_file("/etc/systemd/system/repo-sovereign-ci.service", 0o644, UNIT)?;
    run(cmd("systemctl", &["daemon-reload"]))?;
    run(cmd("systemctl", &["enable", "-q", "--now", "repo-sovereign-ci"]))?;
    println!("\nChecks are on. Use `runs-on: {}` in .forgejo/workflows/*.yml.", p["label"]);
    println!("Repositories made before now need Actions turned on in their settings, under Units.");
    println!("Limits: {} machines at once, {} minutes a day, {} minutes a job.", p["max_machines"], p["max_minutes_per_day"], p["job_minutes"]);
    println!("\nStill to do in Ubicloud:");
    println!("  - Add a payment method, or no machine can start.");
    println!("  - Lower the spending cutoff. It may be as high as $1000.");
    println!("  - A new token can do anything in its project. Restrict it on its own page.");
    Ok(())
}

pub fn stop() -> Res<()> {
    let (c, cloud) = load()?;
    run(cmd("systemctl", &["disable", "-q", "--now", "repo-sovereign-ci"]))?;
    let mut ledger = read_ledger(&c.forge).unwrap_or_default();
    let mut n = 0;
    for name in cloud.list()? {
        if let Some(m) = Machine::parse(&name, &c.forge) {
            cloud.delete(&name)?;
            ledger.end(&m, now());
            n += 1;
        }
    }
    save(&ledger, &c.forge)?;
    println!("Checks are off. Deleted {n} machines.");
    Ok(())
}

pub fn status() {
    if !exists(&format!("{ETC}/ci.conf")) {
        println!("Checks:       not set up");
        return;
    }
    let on = output(cmd("systemctl", &["is-active", "repo-sovereign-ci"])).is_ok();
    println!("Checks:       {}", if on { "on" } else { "OFF" });
    let info = load().and_then(|(c, cloud)| {
        let n = cloud.list()?.iter().filter(|n| Machine::parse(n, &c.forge).is_some()).count();
        let used = read_ledger(&c.forge)?.minutes_today(now(), c.job_minutes);
        Ok(format!("{n} of {} running; {used} of {} minutes used or reserved today", c.max_machines, c.max_minutes_per_day))
    });
    if on {
        if let Some(problem) = current_problem() {
            println!("PROBLEM:      {problem}");
        }
    }
    println!("Machines:     {}", info.unwrap_or_else(|e| format!("UNKNOWN: {e}")));
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_800_000_000;

    fn conf() -> Conf {
        Conf { forge: "ab12".into(), domain: "git.example.com".into(), label: "ubuntu-latest".into(),
               max_machines: 2, max_minutes_per_day: 150, job_minutes: 60 }
    }
    fn job(id: u64) -> Job {
        Job { id, attempt: 1, handle: "h-1".into(), waiting: true }
    }
    fn machine(job: u64, started: u64) -> Machine {
        Machine { runner: job + 100, job, attempt: 1, started }
    }
    fn ids(v: Vec<&Job>) -> Vec<u64> {
        v.iter().map(|j| j.id).collect()
    }

    #[test]
    fn only_our_own_machines_are_recognised() {
        let m = machine(7, T);
        assert_eq!(Machine::parse(&m.name("ab12"), "ab12"), Some(m.clone()));
        for other in ["web-server", "rs-ab12", "rs-ab12-1-2-3", "rs-ab12-1-2-3-4-5", "rs-ab12-1-2-3-x",
                      "rs-ab12-01-2-3-4", "rs-ab123-1-2-3-4", "rs-zz99-1-2-3-4", "xrs-ab12-1-2-3-4", "rs-ab12-+1-2-3-4"] {
            assert_eq!(Machine::parse(other, "ab12"), None, "{other}");
        }
    }

    #[test]
    fn limits_hold() {
        let c = conf();
        let jobs = [job(1), job(2), job(3)];
        let none = Ledger::default();
        assert_eq!(ids(choose(&c, &jobs, &[], &none, T)), [1, 2]);
        assert_eq!(ids(choose(&c, &jobs, &[machine(1, T)], &none, T)), [2]);
        assert!(choose(&c, &jobs, &[machine(8, T), machine(9, T)], &none, T).is_empty());
        // 40 minutes used and one reserved hour leave no room for another hour.
        let used = Ledger(vec![(machine(8, T), Some(T + 2400)), (machine(9, T), None)]);
        assert!(choose(&c, &jobs, &[machine(9, T)], &used, T + 2400).is_empty());
        let busy = [Job { waiting: false, ..job(1) }, job(2)];
        assert_eq!(ids(choose(&c, &busy, &[], &none, T)), [2]);
        // The next day only what is still running counts.
        assert_eq!(used.minutes_today(T + 86400, 60), 60);
        // A job that keeps failing is given up.
        let failed = Ledger((0..3).map(|i| (machine(1, T + i), Some(T + i))).collect());
        assert_eq!(ids(choose(&c, &jobs, &[], &failed, T)), [2, 3]);
    }

    #[test]
    fn machines_end() {
        let (c, m) = (conf(), machine(1, T));
        let (waiting, busy) = (job(1), Job { waiting: false, ..job(1) });
        let end = |j, over, gone, at| finished(&c, &m, j, over, gone, T + at);
        assert_eq!(end(None, 0, true, 5), Some("job over"));
        assert_eq!(end(None, 5, false, 5), None);
        assert_eq!(end(None, 31, false, 40), Some("job over"));
        assert_eq!(end(Some(&waiting), 0, false, 599), None);
        assert_eq!(end(Some(&waiting), 0, false, 601), Some("did not start"));
        assert_eq!(end(Some(&busy), 0, false, 3500), None);
        assert_eq!(end(Some(&busy), 0, false, 3601), Some("time limit"));
    }

    #[test]
    fn ledger_round_trip_and_damage() {
        let l = Ledger(vec![(machine(1, T), None), (machine(2, T), Some(T + 60))]);
        assert_eq!(Ledger::parse(&l.render("ab12"), "ab12").unwrap().0, l.0);
        assert!(Ledger::parse("rs-ab12-1-2-3-4", "ab12").is_err());
        assert!(Ledger::parse("rs-ab12-1-2-3-4 soon", "ab12").is_err());
    }

    #[test]
    fn script_fits_and_takes_nothing_strange() {
        let s = script(&conf(), &"u".repeat(36), &"t".repeat(40), &"h".repeat(80)).unwrap();
        assert!(s.len() < 2000, "{}", s.len());
        for bad in ["", "a b", "$(x)", "a;b", "a'b", "a\nb"] {
            assert!(script(&conf(), "u", "t", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_a_clear_no_is_a_refusal() {
        assert!(refused("POST https://x/vm/a: 400 {\"error\": {\"code\": 400}}"));
        for e in ["POST https://x/vm/a: 500 {\"code\": 400 }", "POST https://x/vm/a: 502 bad: 400 x", "POST https://x: curl: (28) timed out", "POST https://x/vm/a: 200 4", ""] {
            assert!(!refused(e), "{e}");
        }
    }

    #[test]
    fn settings_are_checked() {
        let good = "forge=a\ndomain=git.example.com\nlabel=x\nmax_machines=2\nmax_minutes_per_day=600\njob_minutes=60\n";
        assert!(read_conf(&parse_pairs(good)).is_ok());
        for (a, b) in [("max_machines=2", "max_machines=0"), ("label=x", "label=x;y"), ("max_minutes_per_day=600", "max_minutes_per_day=30"), ("job_minutes=60\n", "")] {
            assert!(read_conf(&parse_pairs(&good.replace(a, b))).is_err(), "{b}");
        }
    }
}
