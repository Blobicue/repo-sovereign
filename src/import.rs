//! Copying repositories from GitHub. Forgejo's own importer does the copying, one repository per
//! request. This chooses them, keeps them private, survives interruptions and checks the result.
//! Nothing here writes to GitHub.

use crate::ci::ask_secret;
use crate::cloud::request_within;
use crate::json::Json;
use crate::util::*;
use crate::{backup, DATA, ETC, STATE};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{stdin, IsTerminal};

const GITHUB: &str = "https://api.github.com";
const FORGE: &str = "http://127.0.0.1:3000/api/v1";
const UNIT: &str = "ownforge-import";
const TOKEN_NAME: &str = "ownforge-import";
const MAX_PAGES: usize = 1000;

fn token_path() -> String {
    format!("{STATE}/import-token")
}

/// Copies that have not passed their check yet, one `user/name` a line. A copy is listed before it
/// is made, so it is still listed if the import is killed, and is checked the next time.
fn unchecked() -> BTreeSet<String> {
    fs::read_to_string(format!("{STATE}/unchecked-imports")).unwrap_or_default().lines().map(String::from).collect()
}

fn mark_unchecked(key: &str, yes: bool) -> Res<()> {
    let mut all = unchecked();
    if yes { all.insert(key.into()) } else { all.remove(key) };
    write_file(&format!("{STATE}/unchecked-imports"), 0o600, &all.into_iter().map(|k| k + "\n").collect::<String>())
}

fn plain(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && !s.starts_with(['-', '.']) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// `OWNER` or `OWNER/REPO`, also as a github.com address.
fn source(text: &str) -> Res<(String, Option<String>)> {
    let t = text.trim_start_matches("https://github.com/").trim_end_matches('/').trim_end_matches(".git");
    let (owner, repo) = match t.split_once('/') {
        Some((o, r)) => (o, Some(r)),
        None => (t, None),
    };
    // A repository on GitHub may start with a dot, such as .github.
    let good = plain(owner) && repo.is_none_or(|r| plain(r.trim_start_matches('.')) && !r.contains(".."));
    if good { Ok((owner.into(), repo.map(String::from))) } else { Err(format!("'{text}' is not OWNER or OWNER/REPO")) }
}

#[derive(Debug, Clone, PartialEq)]
struct Repo {
    owner: String,
    name: String,
    description: String,
    private: bool,
    fork: bool,
    wiki: bool,
    kilobytes: u64,
}

impl Repo {
    fn parse(j: &Json) -> Option<Repo> {
        let yes = |k: &str| j.get(k) == Some(&Json::Bool(true));
        Some(Repo {
            owner: j.get("owner")?.get("login")?.as_str()?.into(),
            name: j.get("name")?.as_str()?.into(),
            description: j.get("description").and_then(|d| d.as_str()).unwrap_or("").chars().take(500).collect(),
            private: yes("private"),
            fork: yes("fork"),
            wiki: yes("has_wiki"),
            kilobytes: j.get("size").and_then(|s| s.as_u64()).unwrap_or(0),
        })
    }

    fn url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.name)
    }
}

struct GitHub(String);

impl GitHub {
    fn get(&self, path: &str) -> Res<Option<Json>> {
        let auth = if self.0.is_empty() { String::new() } else { format!("Bearer {}", self.0) };
        request_within(60, "GET", &format!("{GITHUB}{path}"), &auth, None).map_err(|e| {
            if e.contains(": 401 ") {
                "GitHub does not accept this token".into()
            } else if e.contains("rate limit") {
                "GitHub's hourly limit is reached. Try again in an hour, or use a token".into()
            } else {
                e
            }
        })
    }

    /// Forgejo waits without a word when GitHub's hourly limit is nearly used up, so look first.
    fn check_limit(&self) -> Res<()> {
        let Some(j) = self.get("/rate_limit")? else { return Ok(()) };
        let core = |k: &str| j.get("resources").and_then(|r| r.get("core")).and_then(|c| c.get(k)).and_then(|v| v.as_u64());
        let (Some(left), Some(reset)) = (core("remaining"), core("reset")) else { return Ok(()) };
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        match limit_note(!self.0.is_empty(), left, reset.saturating_sub(now).div_ceil(60)) {
            Some(note) if self.0.is_empty() => Err(note),
            Some(note) => {
                println!("    {note}");
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Every item of a list that comes in pages.
    fn all(&self, path: &str) -> Res<Option<Vec<Json>>> {
        let mut out = Vec::new();
        let mark = if path.contains('?') { '&' } else { '?' };
        for page in 1..=MAX_PAGES {
            let Some(j) = self.get(&format!("{path}{mark}per_page=100&page={page}"))? else { return Ok(None) };
            let items = j.as_array().ok_or("GitHub sent something that is not a list")?;
            out.extend_from_slice(items);
            if items.len() < 100 {
                return Ok(Some(out));
            }
        }
        Err("GitHub's list does not end".into())
    }

    fn repos(&self, owner: &str, one: Option<&str>) -> Res<Vec<Repo>> {
        if let Some(name) = one {
            let hint = if self.0.is_empty() { ". A private repository needs a token" } else { ", or the token may not see it" };
            let j = self.get(&format!("/repos/{owner}/{name}"))?.ok_or(format!("{owner}/{name} was not found on GitHub{hint}"))?;
            return Ok(vec![Repo::parse(&j).ok_or("GitHub's answer was incomplete")?]);
        }
        let mut list = self.all(&format!("/users/{owner}/repos"))?.ok_or(format!("{owner} was not found on GitHub"))?;
        if !self.0.is_empty() {
            list.extend(self.all("/user/repos")?.unwrap_or_default());
        }
        let mut found = BTreeMap::new();
        for j in &list {
            let r = Repo::parse(j).ok_or("GitHub's answer was incomplete")?;
            if r.owner.eq_ignore_ascii_case(owner) {
                found.insert(r.name.to_lowercase(), r);
            }
        }
        Ok(found.into_values().collect())
    }

    /// Branches and tags with what they point at. An absent wiki gives an error.
    fn refs(&self, url: &str) -> Res<BTreeSet<String>> {
        const HELPER: &str = "credential.helper=!f() { echo username=x-access-token; echo \"password=$OWNFORGE_GITHUB\"; }; f";
        let mut args = vec!["git", "-c", "credential.helper="];
        if !self.0.is_empty() {
            args.extend(["-c", HELPER]);
        }
        args.extend(["ls-remote", "--refs", "--heads", "--tags", url]);
        let mut c = as_git(&args);
        c.env("OWNFORGE_GITHUB", &self.0).env("GIT_TERMINAL_PROMPT", "0");
        Ok(ref_lines(&output(c)?))
    }
}

fn limit_note(token: bool, left: u64, minutes: u64) -> Option<String> {
    if token {
        (left < 100).then(|| format!("GitHub's hourly limit is nearly used up. This continues by itself in about {minutes} minutes"))
    } else {
        (left < 30).then(|| format!("GitHub allows only 60 requests an hour without a token, and {left} are left. Use a token, or try again in {minutes} minutes"))
    }
}

fn ref_lines(text: &str) -> BTreeSet<String> {
    text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect()
}

/// Reads Forgejo's database. Every name that goes in was checked with `plain`.
fn sql(query: &str) -> Res<String> {
    output(as_git(&["sqlite3", "-readonly", "-cmd", ".timeout 20000", &format!("{DATA}/data/forgejo.db"), query]))
}

fn count(query: &str) -> Res<u64> {
    sql(query)?.parse().map_err(|_| "Forgejo's database gave no number".into())
}

/// A Forgejo token for as long as the import runs.
struct Forge {
    token: String,
    user: String,
}

fn drop_tokens() -> Res<()> {
    // Forgejo can only remove tokens for someone who types the password.
    output(as_git(&["sqlite3", "-cmd", ".timeout 20000", &format!("{DATA}/data/forgejo.db"),
        &format!("delete from access_token where name like '{TOKEN_NAME}-%'")])).map(|_| ())
}

impl Drop for Forge {
    fn drop(&mut self) {
        if let Err(e) = drop_tokens() {
            eprintln!("ownforge: a Forgejo access token named {TOKEN_NAME}-... of {} was not removed: {e}", self.user);
        }
    }
}

fn find_user(name: &str) -> Res<String> {
    if !plain(name) {
        return Err(format!("'{name}' is not a user name"));
    }
    let row = sql(&format!("select name || ' ' || must_change_password from user where type = 0 and lower_name = '{}'", name.to_lowercase()))?;
    match row.split_once(' ') {
        None => Err(format!("this forge has no user named {name}. An organization cannot be used; move repositories there afterwards")),
        Some((_, "1")) => Err(format!("{name} must sign in once and choose a password first")),
        Some((n, _)) => Ok(n.into()),
    }
}

impl Forge {
    fn open(user: &str) -> Res<Forge> {
        drop_tokens()?;
        let name = format!("{TOKEN_NAME}-{}", std::process::id());
        let out = output(as_git(&[crate::install::BIN, "--config", crate::install::INI, "admin", "user", "generate-access-token",
            "--username", user, "--token-name", &name, "--scopes", "write:repository,write:user", "--raw"]))?;
        Ok(Forge { token: out.lines().last().unwrap_or("").trim().into(), user: user.into() })
    }

    fn call(&self, seconds: u64, method: &str, path: &str, body: Option<&Json>) -> Res<Option<Json>> {
        request_within(seconds, method, &format!("{FORGE}{path}"), &format!("token {}", self.token), body)
    }
}

/// What the forge already has under this name.
#[derive(Debug, PartialEq)]
enum There {
    Nothing,
    /// Copied from the same place before.
    Same,
    /// A copy that Forgejo is still making.
    Busy,
    /// Half a copy, left behind when Forgejo was stopped. Nobody could ever use it.
    Broken,
    Other,
}

/// `row` is status, creation time, unfinished tasks and origin. `started` is when Forgejo started.
fn judge(row: &str, started: u64, url: &str) -> Res<There> {
    if row.is_empty() {
        return Ok(There::Nothing);
    }
    let f: Vec<&str> = row.splitn(4, '|').collect();
    let [status, created, tasks, origin] = f[..] else { return Err("Forgejo's database gave a strange answer".into()) };
    let created: u64 = created.parse().map_err(|_| "Forgejo's database gave a strange date")?;
    let same = origin.trim_end_matches(".git").eq_ignore_ascii_case(url);
    Ok(match (status, same) {
        ("1", true) if tasks == "0" && created < started => There::Broken,
        ("1", _) => There::Busy,
        (_, true) => There::Same,
        _ => There::Other,
    })
}

fn look(user: &str, r: &Repo) -> Res<There> {
    let row = sql(&format!(
        "select r.status, r.created_unix, (select count(*) from task t where t.repo_id = r.id and t.status < 3), r.original_url \
         from repository r join user u on u.id = r.owner_id where u.lower_name = '{}' and r.lower_name = '{}'",
        user.to_lowercase(), r.name.to_lowercase()))?;
    let t = output(cmd("systemctl", &["show", "-P", "ActiveEnterTimestamp", "--timestamp=unix", "forgejo"]))?;
    let started = t.trim_start_matches('@').parse().map_err(|_| "could not tell when Forgejo started")?;
    judge(&row, started, &r.url())
}

/// Compares the copy with GitHub. `Ok` holds a short description of what matched.
fn verify(gh: &GitHub, user: &str, r: &Repo) -> Res<String> {
    let path = format!("/repos/{}/{}", r.owner, r.name);
    let (u, n) = (user.to_lowercase(), r.name.to_lowercase());
    let git = |dir: &str| -> Res<BTreeSet<String>> {
        Ok(ref_lines(&output(as_git(&["git", "--git-dir", dir, "for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/tags"]))?))
    };
    let here = git(&format!("{DATA}/repositories/{u}/{n}.git"))?;
    let mut wrong = Vec::new();
    let mut refs = |what: &str, there: &BTreeSet<String>, here: &BTreeSet<String>| {
        let names: BTreeSet<&str> = there.symmetric_difference(here).filter_map(|l| l.split(' ').nth(1)).collect();
        if !names.is_empty() {
            let few: Vec<&str> = names.iter().take(5).copied().collect();
            wrong.push(format!("{} {what} differ, such as {}", names.len(), few.join(", ")));
        }
    };
    refs("branches or tags", &gh.refs(&format!("{}.git", r.url()))?, &here);
    let mut wiki = "";
    if r.wiki {
        // GitHub says a repository has a wiki even when nobody has written a page.
        if let Ok(there) = gh.refs(&format!("{}.wiki.git", r.url())) {
            let pages = |s: BTreeSet<String>| s.iter().filter_map(|l| l.split(' ').next()).map(|h| format!("{h} wiki")).collect::<BTreeSet<_>>();
            refs("wiki versions", &pages(there), &pages(git(&format!("{DATA}/repositories/{u}/{n}.wiki.git")).unwrap_or_default()));
            wiki = ", wiki";
        }
    }

    let id = format!("(select r.id from repository r join user u on u.id = r.owner_id where u.lower_name = '{u}' and r.lower_name = '{n}')");
    let issues = gh.all(&format!("{path}/issues?state=all"))?.unwrap_or_default();
    let pulls = issues.iter().filter(|i| i.get("pull_request").is_some()).count() as u64;
    let releases = gh.all(&format!("{path}/releases"))?.unwrap_or_default();
    let files: usize = releases.iter().map(|r| r.get("assets").and_then(|a| a.as_array()).map_or(0, |a| a.len())).sum();
    let numbers = [
        ("issues", issues.len() as u64 - pulls, count(&format!("select count(*) from issue where is_pull = 0 and repo_id = {id}"))?),
        ("pull requests", pulls, count(&format!("select count(*) from issue where is_pull = 1 and repo_id = {id}"))?),
        ("releases", releases.len() as u64, count(&format!("select count(*) from release where is_tag = 0 and repo_id = {id}"))?),
        ("release files", files as u64, count(&format!(
            "select count(*) from attachment where release_id in (select id from release where is_tag = 0 and repo_id = {id})"))?),
    ];
    for (what, there, here) in &numbers {
        if there != here {
            wrong.push(format!("GitHub has {there} {what}, the copy has {here}"));
        }
    }
    if !wrong.is_empty() {
        return Err(wrong.join("; "));
    }
    let parts: Vec<String> = numbers.iter().map(|(what, n, _)| format!("{n} {what}")).collect();
    Ok(format!("{} branches and tags, {}{wiki}", here.len(), parts.join(", ")))
}

/// Imported workflows may publish things or cost money, so the owner turns them on.
fn finish(gh: &GitHub, forge: &Forge, r: &Repo) -> Res<String> {
    let off = Json::obj([("has_actions", Json::Bool(false))]);
    forge.call(60, "PATCH", &format!("/repos/{}/{}", forge.user, r.name), Some(&off))?.ok_or("the copy has disappeared")?;
    let result = verify(gh, &forge.user, r).map_err(|e| {
        format!("copied, but the check did not pass: {e}.\n    Run this again to repeat the check. To copy it afresh, first delete the copy in Forgejo")
    })?;
    mark_unchecked(&format!("{}/{}", forge.user, r.name), false)?;
    Ok(result)
}

enum Outcome {
    Copied(String),
    Skipped,
}

fn copy(gh: &GitHub, forge: &Forge, r: &Repo, public: bool) -> Res<Outcome> {
    // One at a time, so that a backup can run between two repositories but never during one.
    let _lock = backup::wait_for_lock()?;
    let key = format!("{}/{}", forge.user, r.name);
    let path = format!("/repos/{key}");
    match look(&forge.user, r)? {
        There::Same if unchecked().contains(&key) => {
            return finish(gh, forge, r).map(Outcome::Copied);
        }
        There::Same => return Ok(Outcome::Skipped),
        There::Other => return Err(format!("{key} already exists here and did not come from {}", r.url())),
        There::Busy => return Err("Forgejo is still copying it. Run this again later".into()),
        There::Broken => {
            gh.check_limit()?;
            println!("    removing half a copy from an interrupted import");
            forge.call(300, "DELETE", &path, None)?;
        }
        There::Nothing => gh.check_limit()?,
    }
    let s = |v: &str| Json::Str(v.into());
    let mut body = Json::obj([
        ("clone_addr", s(&format!("{}.git", r.url()))),
        ("service", s("github")),
        ("repo_owner", s(&forge.user)),
        ("repo_name", s(&r.name)),
        ("description", s(&r.description)),
        ("private", Json::Bool(r.private || !public)),
        ("auth_token", s(&gh.0)),
    ]);
    if let Json::Object(m) = &mut body {
        for k in ["lfs", "wiki", "milestones", "labels", "issues", "pull_requests", "releases"] {
            m.insert(k.into(), Json::Bool(true));
        }
    }
    mark_unchecked(&key, true)?;
    forge.call(24 * 3600, "POST", "/repos/migrate", Some(&body))?.ok_or("Forgejo has no importer")?;
    finish(gh, forge, r).map(Outcome::Copied)
}

fn choose(gh: &GitHub, from: &str) -> Res<Vec<Repo>> {
    let (owner, one) = source(from)?;
    let (forks, mut list): (Vec<Repo>, Vec<Repo>) = gh.repos(&owner, one.as_deref())?.into_iter().partition(|r| r.fork && one.is_none());
    if !forks.is_empty() {
        println!("Leaving out {} forks. To copy one, name it: --from {owner}/{}", forks.len(), forks[0].name);
    }
    list.retain(|r| {
        let ok = plain(r.name.trim_start_matches('.'));
        if !ok { println!("Leaving out a repository with an unusual name"); }
        ok
    });
    if list.is_empty() { Err(format!("there is nothing to copy from {owner}")) } else { Ok(list) }
}

fn ask_token(file: Option<String>) -> Res<String> {
    let t = match file {
        Some(f) => {
            let t = fs::read_to_string(&f).map_err(|e| format!("could not read {f}: {e}"))?.trim().to_string();
            if t.is_empty() {
                return Err(format!("{f} is empty"));
            }
            t
        }
        None if stdin().is_terminal() => {
            println!("A GitHub token is needed for private repositories, and for more than a few issues.");
            println!("Without one, only public repositories are copied.\n");
            println!("  1. Open https://github.com/settings/personal-access-tokens/new");
            println!("  2. Repository access: All repositories, or the ones to copy");
            println!("  3. Permissions, all Read-only: Contents, Issues, Pull requests");
            println!("  4. Paste it here. It is not shown. Or press Enter to go on without one\n");
            ask_secret("GitHub token:")?
        }
        None => String::new(),
    };
    if t.bytes().any(|b| !(b.is_ascii_alphanumeric() || b == b'_')) {
        return Err("this does not look like a GitHub token".into());
    }
    Ok(t)
}

pub fn start(from: &str, to: Option<String>, token_file: Option<String>, list_only: bool, public: bool) -> Res<()> {
    source(from)?;
    if !list_only && !exists(&format!("{ETC}/installed")) {
        return Err("run ownforge install first".into());
    }
    let user = match (&to, list_only) {
        (Some(u), false) => find_user(u)?,
        (None, false) => return Err("--to is required: the user here who will own the copies".into()),
        _ => String::new(),
    };
    if output(cmd("systemctl", &["is-active", UNIT])).is_ok() {
        return Err(format!("an import is already running. See: journalctl -fu {UNIT}"));
    }
    let gh = GitHub(ask_token(token_file)?);
    let list = choose(&gh, from)?;
    let kb: u64 = list.iter().map(|r| r.kilobytes).sum();
    for r in &list {
        println!("  {}/{}{}, {} MB", r.owner, r.name, if r.private { " (private)" } else { "" }, r.kilobytes.div_ceil(1024));
    }
    println!("{} repositories, about {} MB without release files", list.len(), kb.div_ceil(1024));
    if list_only {
        return Ok(());
    }
    if gh.0.is_empty() {
        println!("Without a token, a repository with more than a few issues can pause for up to an hour.");
    }
    let free: u64 = output(cmd("df", &["--output=avail", "-k", DATA]))?.lines().last().and_then(|l| l.trim().parse().ok()).unwrap_or(0);
    if kb.saturating_mul(2) + 1024 * 1024 > free {
        return Err(format!("the disk has only {} MB free", free / 1024));
    }
    // The service reads this file once and deletes it.
    write_file(&token_path(), 0o600, &gh.0)?;
    let mut args = vec!["import-now", "--from", from, "--to", &user];
    if public {
        args.push("--keep-public");
    }
    let result = in_service(UNIT, &args);
    let _ = fs::remove_file(token_path());
    result.map_err(|_| "not everything was copied; see above. Running it again skips what is already here".into())
}

pub fn import_now(from: &str, to: &str, public: bool) -> Res<()> {
    let token = fs::read_to_string(token_path()).map_err(|_| "use import-github")?;
    let _ = fs::remove_file(token_path());
    let gh = GitHub(token);
    let user = find_user(to)?;
    let list = choose(&gh, from)?;
    let forge = Forge::open(&user)?;
    let (mut copied, mut skipped, mut failed) = (0, 0, Vec::new());
    for (i, r) in list.iter().enumerate() {
        println!("==> {} of {}: {}", i + 1, list.len(), r.name);
        match copy(&gh, &forge, r, public) {
            Ok(Outcome::Copied(what)) => {
                println!("    copied and checked: {what}");
                copied += 1;
            }
            Ok(Outcome::Skipped) => {
                println!("    already here, skipped");
                skipped += 1;
            }
            Err(e) => {
                println!("    PROBLEM: {e}");
                failed.push(r.name.as_str());
            }
        }
    }
    println!("\n{copied} copied, {skipped} already here, {} with problems{}{}", failed.len(), if failed.is_empty() { "" } else { ": " }, failed.join(", "));
    if copied > 0 {
        println!("{}", if public { "Repositories that are public on GitHub are public here too." } else { "All copies are private. Change that in a repository's settings." });
        println!("Actions are off in the copies. Read a repository's workflows before turning them on.");
        println!("Not copied: secrets, webhooks, deploy keys, branch protection, discussions, projects, packages.");
        println!("Keep the originals until you have looked at the copies. To back up now: ownforge backup");
    }
    if failed.is_empty() { Ok(()) } else { Err("some repositories had problems".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources() {
        assert_eq!(source("a-b").unwrap(), ("a-b".into(), None));
        for t in ["a/b.c", "https://github.com/a/b.c", "https://github.com/a/b.c.git", "https://github.com/a/b.c/"] {
            assert_eq!(source(t).unwrap(), ("a".into(), Some("b.c".into())), "{t}");
        }
        assert!(source("a/.github").is_ok());
        assert_eq!(source("https://github.com/a/").unwrap(), ("a".into(), None));
        for bad in ["", "/", "a/b/c", "a/..", "a/b'c", "a b", "-a", "https://example.com/a/b", "a/b?x"] {
            assert!(source(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_dead_half_copies_are_removed() {
        let u = "https://github.com/a/b";
        let j = |row: &str| judge(row, 1000, u).unwrap();
        assert_eq!(j(""), There::Nothing);
        assert_eq!(j("0|900|0|https://github.com/a/b.git"), There::Same);
        assert_eq!(j("1|900|0|https://github.com/a/b.git"), There::Broken);
        assert_eq!(j("1|1000|0|https://github.com/a/b.git"), There::Busy);
        assert_eq!(j("1|900|1|https://github.com/a/b.git"), There::Busy);
        assert_eq!(j("1|900|0|https://github.com/x/b.git"), There::Busy);
        assert_eq!(j("0|900|0|"), There::Other);
        assert_eq!(j("0|900|0|https://github.com/x/b.git"), There::Other);
        assert!(judge("0|900", 1000, u).is_err());
    }

    #[test]
    fn a_low_limit_is_mentioned() {
        assert!(limit_note(false, 60, 5).is_none() && limit_note(true, 100, 5).is_none());
        assert!(limit_note(false, 29, 5).unwrap().contains("try again in 5 minutes"));
        assert!(limit_note(true, 99, 5).unwrap().contains("continues by itself"));
    }

    #[test]
    fn refs_compare() {
        assert_eq!(ref_lines("ab\trefs/heads/main\n\ncd\trefs/tags/v1"), ref_lines("cd refs/tags/v1\nab refs/heads/main\n"));
        assert_ne!(ref_lines("ab refs/heads/main"), ref_lines("ac refs/heads/main"));
    }
}
