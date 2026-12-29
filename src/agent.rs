//! An account for a coding agent, which can reach only the repositories the owner names and
//! cannot change their default branch. Forgejo itself enforces this, whatever the agent runs.

use crate::config::Config;
use crate::forge::{call, drop_tokens, make_token, plain, sql, Forge};
use crate::install::{wait_healthy, BIN, INI};
use crate::json::Json;
use crate::util::*;
use crate::{backup, ETC};
use std::fs;

const CLIENTS: &str = "https://github.com/Blobicue/repo-gate-mcp#connect-your-client";

fn s(v: &str) -> Json {
    Json::Str(v.into())
}

fn list(names: &[String]) -> Json {
    Json::Array(names.iter().map(|n| s(n)).collect())
}

/// `OWNER/REPO,OWNER/REPO`
fn repos(text: &str) -> Res<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (o, r) = part.split_once('/').filter(|(o, r)| plain(o) && plain(r.trim_start_matches('.')) && *r != "..").ok_or(format!("'{part}' is not OWNER/REPO"))?;
        if !out.iter().any(|(a, b)| a.eq_ignore_ascii_case(o) && b.eq_ignore_ascii_case(r)) {
            out.push((o.into(), r.into()));
        }
    }
    if out.is_empty() { Err("--repos needs at least one OWNER/REPO".into()) } else { Ok(out) }
}

/// Marks the accounts made here, so that nobody else's account is ever changed. It is part of the
/// database, so it survives a restore.
fn email(name: &str, domain: &str) -> String {
    format!("{}@agents.noreply.{domain}", name.to_lowercase())
}

fn domain() -> Res<String> {
    let t = fs::read_to_string(format!("{ETC}/repo-sovereign.conf")).map_err(|_| "run repo-sovereign install first")?;
    Ok(Config::parse(&t)?.domain)
}

/// Whether the agent account exists. An account of that name that was not made here is an error.
fn exists_here(name: &str, domain: &str) -> Res<bool> {
    let row = sql(&format!("select email from user where lower_name = '{}'", name.to_lowercase()))?;
    if row.is_empty() {
        Ok(false)
    } else if row == email(name, domain) {
        Ok(true)
    } else {
        Err(format!("{name} is an account that repo-sovereign did not make. Choose another --name"))
    }
}

fn admin() -> Res<Forge> {
    let user = sql("select name from user where type = 0 and is_admin = 1 and is_active = 1 and prohibit_login = 0 and must_change_password = 0 order by id limit 1")?;
    if user.is_empty() {
        return Err("no administrator has signed in and chosen a password yet".into());
    }
    Forge::open("agent-task", &user, "write:admin,write:repository,read:user")
}

/// The repositories the account can reach now, as `owner/name`.
fn reachable(name: &str) -> Res<Vec<String>> {
    let rows = sql(&format!(
        "select r.owner_name || '/' || r.name from collaboration c join repository r on r.id = c.repo_id \
         join user u on u.id = c.user_id where u.lower_name = '{}' order by 1", name.to_lowercase()))?;
    Ok(rows.lines().map(String::from).collect())
}

struct Target {
    full: String,
    branch: String,
}

/// Looks at a repository before anything is changed.
fn inspect(a: &Forge, owner: &str, repo: &str) -> Res<Target> {
    let r = a.call(60, "GET", &format!("/repos/{owner}/{repo}"), None)?.ok_or(format!("this forge has no repository {owner}/{repo}"))?;
    let text = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let full = text("full_name");
    let yes = |k: &str| r.get(k) == Some(&Json::Bool(true));
    if yes("empty") {
        return Err(format!("{full} is empty. Push something to it first, so that there is a branch to protect"));
    }
    if yes("archived") || yes("mirror") {
        return Err(format!("{full} is an archive or a mirror, which nobody can change"));
    }
    if sql(&format!("select type from user where lower_name = '{}'", owner.to_lowercase()))? != "0" {
        return Err(format!("{full} belongs to an organization, which agent-setup does not support yet"));
    }
    let branch = text("default_branch");
    // It goes into a list, a pattern and a command to paste.
    if branch.is_empty() || !branch.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)) {
        return Err(format!("{full} has a default branch with an unusual name"));
    }
    Ok(Target { full, branch })
}

/// Protects the default branch unless a rule covers it already. Everyone who could push to it
/// before still can, except agents.
fn protect(a: &Forge, t: &Target, domain: &str) -> Res<()> {
    let b = a.call(60, "GET", &format!("/repos/{}/branches/{}", t.full, encode(&t.branch)), None)?.ok_or(format!("{} has no branch {}", t.full, t.branch))?;
    if b.get("protected") == Some(&Json::Bool(true)) {
        return Ok(());
    }
    let (owner, repo) = t.full.split_once('/').ok_or("a repository without an owner")?;
    let rows = sql(&format!(
        "select u.name from repository r join collaboration c on c.repo_id = r.id and c.mode >= 2 join user u on u.id = c.user_id \
         where r.lower_name = '{}' and lower(r.owner_name) = '{}' and u.email not like '%@agents.noreply.{domain}' order by 1",
        repo.to_lowercase(), owner.to_lowercase()))?;
    let mut people = vec![owner.to_string()];
    people.extend(rows.lines().map(String::from));
    let yes = || Json::Bool(true);
    let rule = Json::obj([
        ("rule_name", s(&t.branch)),
        ("enable_push", yes()),
        ("enable_push_whitelist", yes()),
        ("push_whitelist_usernames", list(&people)),
        ("push_whitelist_deploy_keys", yes()),
        ("enable_merge_whitelist", yes()),
        ("merge_whitelist_usernames", list(&people)),
    ]);
    a.call(60, "POST", &format!("/repos/{}/branch_protections", t.full), Some(&rule))?.ok_or("Forgejo cannot protect branches")?;
    println!("    {}: only {} can now push or merge to {}", t.full, people.join(", "), t.branch);
    Ok(())
}

/// Percent-encodes a branch name for a URL.
fn encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Asks Forgejo, as the agent, what the agent may do.
fn verify(token: &str, targets: &[Target], write: bool) -> Res<()> {
    let get = |path: &str| call(token, 60, "GET", path, None)?.ok_or(format!("the agent cannot see {path}"));
    let yes = |j: Option<&Json>| j == Some(&Json::Bool(true));
    for t in targets {
        let r = get(&format!("/repos/{}", t.full))?;
        let may = |k: &str| yes(r.get("permissions").and_then(|p| p.get(k)));
        if may("admin") || may("push") != write || !may("pull") {
            return Err(format!("the agent's access to {} is not what it should be", t.full));
        }
        let b = get(&format!("/repos/{}/branches/{}", t.full, encode(&t.branch)))?;
        if yes(b.get("user_can_push")) || yes(b.get("user_can_merge")) {
            return Err(format!(
                "{0} has its own rule for {1}, which lets the agent change it. In the settings of {0}, under Branches, \
                 allow pushing and merging only for people you list, or delete the rule and run this again", t.full, t.branch));
        }
    }
    let seen = get("/user/repos?limit=50")?;
    let extra = seen.as_array().unwrap_or(&[]).iter().filter_map(|r| r.get("full_name")?.as_str()).find(|n| !targets.iter().any(|t| t.full == *n));
    match extra {
        Some(n) => Err(format!("the agent can also reach {n}")),
        None => Ok(()),
    }
}

/// Forgejo lets everyone fork without limit unless told otherwise. A fork would belong to the agent,
/// and it could start checks there.
fn limit_forks(ini: &str) -> Res<Option<String>> {
    const KEY: &str = "ALLOW_FORK_WITHOUT_MAXIMUM_LIMIT";
    let (before, rest) = ini.split_once("[repository]\n").ok_or(format!("{INI} has no [repository] section"))?;
    let (section, after) = rest.split_at(rest.find("\n[").map_or(rest.len(), |i| i + 1));
    let is_key = |l: &&str| l.split('=').next().is_some_and(|k| k.trim() == KEY);
    if section.lines().filter(is_key).any(|l| l.ends_with("false")) {
        return Ok(None);
    }
    let kept: String = section.lines().filter(|l| !is_key(l)).map(|l| format!("{l}\n")).collect();
    Ok(Some(format!("{before}[repository]\n{KEY} = false\n{kept}{after}")))
}

fn tokens_of(name: &str) -> String {
    format!("uid = (select id from user where lower_name = '{}')", name.to_lowercase())
}

fn take_away(a: &Forge, name: &str, repos: &[String]) -> Res<()> {
    for r in repos {
        a.call(60, "DELETE", &format!("/repos/{r}/collaborators/{name}"), None)?;
        println!("    {r}: access removed");
    }
    Ok(())
}

pub fn setup(name: &str, wanted: &str, read_only: bool) -> Res<()> {
    let domain = domain()?;
    if !plain(name) || name.len() > 40 {
        return Err(format!("'{name}' is not a good account name"));
    }
    let known = exists_here(name, &domain)?;
    // Not while a backup or an import runs, because this may restart Forgejo.
    let _lock = backup::wait_for_lock()?;
    let a = admin()?;
    let targets = repos(wanted)?.iter().map(|(o, r)| inspect(&a, o, r)).collect::<Res<Vec<_>>>()?;

    if let Some(ini) = limit_forks(&fs::read_to_string(INI).map_err(|e| e.to_string())?)? {
        println!("==> Turning off forks for accounts that may have no repositories");
        write_file(INI, 0o640, &ini)?;
        run(cmd("chown", &["root:git", INI]))?;
        run(cmd("systemctl", &["restart", "forgejo"]))?;
        wait_healthy()?;
    }
    if known {
        println!("==> Updating the account {name}. Its old token stops working");
        drop_tokens(&tokens_of(name))?;
    } else {
        println!("==> Making the account {name}");
        output(as_git(&[BIN, "--config", INI, "admin", "user", "create", "--restricted", "--username", name,
            "--email", &email(name, &domain), "--random-password", "--must-change-password=false"]))?;
    }
    // Without its own repositories or forks it cannot start checks outside the ones it was given.
    let limits = Json::obj([
        ("source_id", Json::Uint(0)), ("login_name", s(name)), ("restricted", Json::Bool(true)), ("admin", Json::Bool(false)),
        ("max_repo_creation", Json::Uint(0)), ("allow_create_organization", Json::Bool(false)),
    ]);
    a.call(60, "PATCH", &format!("/admin/users/{name}"), Some(&limits))?.ok_or("the new account has disappeared")?;

    println!("==> Giving access");
    let old: Vec<String> = reachable(name)?.into_iter().filter(|r| !targets.iter().any(|t| t.full == *r)).collect();
    take_away(&a, name, &old)?;
    let result = give(&a, name, &targets, read_only, &domain);
    let token = match result {
        Ok(t) => t,
        Err(e) => {
            // Better no access than access that was not checked.
            drop_tokens(&tokens_of(name))?;
            take_away(&a, name, &reachable(name)?)?;
            return Err(format!("{e}.\n{name} now has no access to anything"));
        }
    };
    println!("==> Checked as {name}: it can {} {} and nothing else, and cannot change a default branch",
        if read_only { "read" } else { "read and write" }, targets.iter().map(|t| t.full.as_str()).collect::<Vec<_>>().join(", "));
    print!("{}", instructions(name, &domain, &token, &targets, read_only));
    Ok(())
}

fn give(a: &Forge, name: &str, targets: &[Target], read_only: bool, domain: &str) -> Res<String> {
    for t in targets {
        if !read_only {
            protect(a, t, domain)?;
        }
        let level = if read_only { "read" } else { "write" };
        a.call(60, "PUT", &format!("/repos/{}/collaborators/{name}", t.full), Some(&Json::obj([("permission", s(level))])))?
            .ok_or(format!("could not give access to {}", t.full))?;
        println!("    {}: {level}", t.full);
    }
    let scopes = if read_only { "read:repository,read:user" } else { "write:repository,read:user" };
    let token = make_token(name, "agent", scopes)?;
    verify(&token, targets, !read_only)?;
    Ok(token)
}

fn instructions(name: &str, domain: &str, token: &str, targets: &[Target], read_only: bool) -> String {
    let mut branches: Vec<&str> = targets.iter().map(|t| t.branch.as_str()).collect();
    branches.sort();
    branches.dedup();
    let values = [
        ("ACCESS_LEVEL", if read_only { "read".to_string() } else { "write_branch".to_string() }),
        ("ALLOWED_REPOS", targets.iter().map(|t| t.full.as_str()).collect::<Vec<_>>().join(",")),
        ("PROTECTED_BRANCHES", branches.join(",")),
    ];
    let unix: String = values.iter().map(|(k, v)| format!("{k}='{v}' ")).collect();
    let windows: String = values.iter().map(|(k, v)| format!("$env:{k}='{v}'; ")).collect();
    let file = format!("{domain}-{name}.token");
    let rest = format!("repo-gate-mcp mcp-config --client CLIENT --provider forgejo --forgejo-url https://{domain} --forgejo-token-file");
    format!(
        "\nThe agent's token, shown only now:\n\n    {token}\n\n\
         On the computer where your agent runs:\n\n\
         1. Install repo-gate-mcp:  cargo install repo-gate-mcp --locked\n   \
            or download it from https://github.com/Blobicue/repo-gate-mcp/releases\n\n\
         2. Save the token in a file. Run this, paste the token, press Enter:\n\n   \
            Linux, macOS:  mkdir -p ~/.repo-gate-mcp && (umask 077; head -n 1 > ~/.repo-gate-mcp/{file})\n   \
            PowerShell:    mkdir -Force ~/.repo-gate-mcp > $null; Read-Host | Set-Content ~/.repo-gate-mcp/{file}\n\n\
         3. Print the settings for your agent. Replace CLIENT with its name, from {CLIENTS}\n\n   \
            Linux, macOS:  {unix}{rest} ~/.repo-gate-mcp/{file}\n\n   \
            PowerShell:    {windows}{rest} $HOME/.repo-gate-mcp/{file}\n\n\
         To change the repositories, run agent-setup again with the full list. To end access: repo-sovereign agent-remove --name {name}\n"
    )
}

pub fn remove(name: &str) -> Res<()> {
    let domain = domain()?;
    if !plain(name) || !exists_here(name, &domain)? {
        return Err(format!("there is no agent named {name}"));
    }
    // The token first: from here on the agent can do nothing, whatever happens next.
    drop_tokens(&tokens_of(name))?;
    println!("    the token no longer works");
    take_away(&admin()?, name, &reachable(name)?)?;
    println!("{name} has no access any more. The account stays, so that its work keeps its name. Branch protection stays too.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_lists() {
        assert_eq!(repos("a/b, A/B,c/.d").unwrap(), [("a".into(), "b".into()), ("c".into(), ".d".into())]);
        for bad in ["", ",", "a", "a/", "/b", "a/b/c", "a/b'", "a/..", "a/b c", "*/*", "a/*"] {
            assert!(repos(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn forks_are_limited_once() {
        let new = limit_forks("[a]\nX = 1\n\n[repository]\nROOT = /r\n\n[b]\nY = 2\n").unwrap().unwrap();
        assert_eq!(new, "[a]\nX = 1\n\n[repository]\nALLOW_FORK_WITHOUT_MAXIMUM_LIMIT = false\nROOT = /r\n\n[b]\nY = 2\n");
        assert_eq!(limit_forks(&new).unwrap(), None);
        let on = new.replace("= false", "= true");
        assert_eq!(limit_forks(&on).unwrap().unwrap(), new);
        assert!(limit_forks("[b]\n").is_err());
    }

    #[test]
    fn branches_in_urls() {
        assert_eq!(encode("release/1.x"), "release%2F1.x");
        assert_eq!(encode("a b?ü"), "a%20b%3F%C3%BC");
    }

    #[test]
    fn instructions_carry_the_limits() {
        let t = |full: &str, branch: &str| Target { full: full.into(), branch: branch.into() };
        let text = instructions("bot", "git.example.com", "TOKEN", &[t("a/b", "main"), t("a/c", "trunk"), t("a/d", "main")], false);
        for part in ["TOKEN", "ACCESS_LEVEL='write_branch'", "ALLOWED_REPOS='a/b,a/c,a/d'", "PROTECTED_BRANCHES='main,trunk'", "https://git.example.com ", "$env:ACCESS_LEVEL='write_branch';"] {
            assert!(text.contains(part), "{part}");
        }
        assert!(instructions("bot", "d", "T", &[t("a/b", "main")], true).contains("ACCESS_LEVEL='read'"));
    }
}
