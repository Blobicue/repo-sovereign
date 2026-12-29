//! Options, their checks, and the configuration files written from them.

use crate::util::Res;

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub domain: String,
    pub backup_repo: String,
    pub local_certs: bool,
}

impl Config {
    pub fn render(&self) -> String {
        format!(
            "domain={}\nbackup_repo={}\nlocal_certs={}\n",
            self.domain, self.backup_repo, self.local_certs
        )
    }

    pub fn parse(text: &str) -> Res<Self> {
        let (mut domain, mut repo, mut local) = (None, None, None);
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let (k, v) = line.split_once('=').ok_or(format!("bad line: {line}"))?;
            match k {
                "domain" => domain = Some(check_domain(v)?),
                "backup_repo" => repo = Some(check_repo(v)?),
                "local_certs" => {
                    local = Some(v.parse().map_err(|_| "local_certs must be true or false")?)
                }
                _ => return Err(format!("unknown setting: {k}")),
            }
        }
        Ok(Config {
            domain: domain.ok_or("domain is missing")?,
            backup_repo: repo.ok_or("backup_repo is missing")?,
            local_certs: local.ok_or("local_certs is missing")?,
        })
    }
}

/// The domain is written into several configuration files, so accept only a plain host name.
pub fn check_domain(d: &str) -> Res<String> {
    let label = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if d.len() <= 253 && d.contains('.') && d.split('.').all(label) {
        Ok(d.to_string())
    } else {
        Err(format!("'{d}' is not a domain such as git.example.com (use lower case)"))
    }
}

pub fn check_repo(r: &str) -> Res<String> {
    if r.is_empty() || r.starts_with('-') || r.chars().any(|c| c.is_control()) {
        return Err("--backup-repo must be a restic repository, such as s3:https://host/bucket".into());
    }
    // A login in the address would end up in process lists and in repo-sovereign.conf.
    if r.split_once("://").is_some_and(|(_, rest)| rest.split('/').next().unwrap_or("").contains('@')) {
        return Err("put the backup login in the --backup-env file, not in the address".into());
    }
    Ok(r.to_string())
}

pub fn check_user(u: &str) -> Res<String> {
    let ok = !u.is_empty()
        && u.len() <= 39
        && u.as_bytes()[0].is_ascii_alphanumeric()
        && u.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok && !["admin", "git", "user"].contains(&u.to_lowercase().as_str()) {
        Ok(u.to_string())
    } else {
        Err(format!("'{u}' cannot be used as the first account's name"))
    }
}

/// `KEY=value` lines handed to restic, such as storage keys. Only names restic uses are taken.
pub fn parse_env(text: &str) -> Res<Vec<(String, String)>> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line.split_once('=').ok_or("backup env file: every line must be NAME=value")?;
        let known = ["AWS_", "B2_", "AZURE_", "GOOGLE_", "OS_", "ST_", "RESTIC_REST_"];
        if !known.iter().any(|p| k.starts_with(p)) {
            return Err(format!("backup env file: '{k}' is not a storage setting"));
        }
        out.push((k.to_string(), v.trim_matches('"').to_string()));
    }
    Ok(out)
}

pub struct Secrets {
    pub secret_key: String,
    pub internal_token: String,
    pub jwt: String,
}

pub fn app_ini(domain: &str, s: &Secrets) -> String {
    format!(
        "; Written once by repo-sovereign. You can edit this file; restart forgejo afterwards.
APP_NAME = {domain}
RUN_USER = git
RUN_MODE = prod
WORK_PATH = {data}

[server]
PROTOCOL = http
HTTP_ADDR = 127.0.0.1
HTTP_PORT = 3000
DOMAIN = {domain}
SSH_DOMAIN = {domain}
ROOT_URL = https://{domain}/
LFS_START_SERVER = true
LFS_JWT_SECRET = {jwt}

[database]
DB_TYPE = sqlite3
{SAFE_DATABASE}PATH = {data}/data/forgejo.db

[repository]
ROOT = {data}/repositories
; Otherwise an account that may have no repositories, such as an agent's, could still fork.
ALLOW_FORK_WITHOUT_MAXIMUM_LIMIT = false

[service]
DISABLE_REGISTRATION = true
DEFAULT_KEEP_EMAIL_PRIVATE = true
NO_REPLY_ADDRESS = noreply.{domain}

[picture]
DISABLE_GRAVATAR = true

[session]
COOKIE_SECURE = true

[security]
INSTALL_LOCK = true
SECRET_KEY = {key}
INTERNAL_TOKEN = {token}

[oauth2]
JWT_SECRET = {jwt}

[git.config]
; Without this, a power cut during a push can damage the repository.
core.fsync = all

[actions]
; Turned on by: repo-sovereign ci-setup
ENABLED = false

[log]
MODE = console
LEVEL = Info
",
        data = crate::DATA,
        jwt = s.jwt,
        key = s.secret_key,
        token = s.internal_token,
    )
}

/// By default SQLite tells people that a change is saved before it is on the disk, and a power cut
/// then loses it: a new repository, an issue, a comment. Forgejo has no setting for this, but passes
/// the journal mode on to SQLite's driver as it is, so a second option can follow it.
const SAFE_DATABASE: &str = "; The second part makes sure that a change is on the disk before it counts as saved.
SQLITE_JOURNAL_MODE = WAL&_synchronous=FULL
";

/// The same settings for servers whose app.ini is older than they are. None if nothing is missing.
pub fn app_ini_update(old: &str) -> Option<String> {
    let has = |key: &str| old.lines().any(|l| l.trim_start().to_lowercase().starts_with(key));
    let mut new = old.trim_end().to_string() + "\n";
    if !has("sqlite_journal_mode") {
        new = new.replacen("\nDB_TYPE = sqlite3\n", &format!("\nDB_TYPE = sqlite3\n{SAFE_DATABASE}"), 1);
    }
    if !has("core.fsync") {
        new += "\n[git.config]\n; Added by an upgrade: without this, a power cut can damage repositories.\ncore.fsync = all\n";
    }
    (new.trim_end() != old.trim_end()).then_some(new)
}

pub fn caddyfile(c: &Config) -> String {
    // Browsers remember to use only HTTPS. Not with test certificates, which browsers do not trust.
    let tls = if c.local_certs { "\ttls internal\n" } else { "\theader Strict-Transport-Security max-age=31536000\n" };
    format!(
        "{}\n{} {{\n{tls}\tencode zstd gzip\n\theader X-Content-Type-Options nosniff\n\theader ?Referrer-Policy strict-origin-when-cross-origin\n\treverse_proxy 127.0.0.1:3000\n}}\n",
        crate::MARK, c.domain
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domains() {
        for ok in ["git.example.com", "a-b.example.org", "x1.io"] {
            assert!(check_domain(ok).is_ok(), "{ok}");
        }
        for bad in ["", "localhost", "a b.com", "Git.example.com", "a.com {", "a.com\nx", "-a.com", "a..com", "a.com/", "https://a.com", "*.a.com"] {
            assert!(check_domain(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn older_settings_are_completed_once() {
        let new = app_ini_update("[database]\nDB_TYPE = sqlite3\nPATH = x\n").unwrap();
        assert!(new.contains("DB_TYPE = sqlite3\n; The second") && new.contains("\nSQLITE_JOURNAL_MODE = WAL&_synchronous=FULL\nPATH = x\n"));
        assert!(new.ends_with("[git.config]\n; Added by an upgrade: without this, a power cut can damage repositories.\ncore.fsync = all\n"));
        assert!(app_ini_update(&new).is_none());
        let chosen = "[database]\nDB_TYPE = sqlite3\nSQLITE_JOURNAL_MODE = DELETE\n[git.config]\n core.fsync = none\n";
        assert!(app_ini_update(chosen).is_none(), "the owner's choices stay");
        let s = Secrets { secret_key: "a".into(), internal_token: "b".into(), jwt: "c".into() };
        assert!(app_ini_update(&app_ini("git.example.com", &s)).is_none(), "a new server has them all");
    }

    #[test]
    fn repos_and_users() {
        assert!(check_repo("s3:https://s3.example.com/bucket").is_ok());
        assert!(check_repo("sftp:backup@host:/data").is_ok());
        for bad in ["", "--password-command=x", "a\nb", "rest:https://me:pw@host/x"] {
            assert!(check_repo(bad).is_err(), "{bad:?}");
        }
        assert!(check_user("blob").is_ok());
        for bad in ["", "admin", "Git", "-x", "a b", "a;b"] {
            assert!(check_user(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn config_round_trip_and_refusals() {
        let c = Config { domain: "git.example.com".into(), backup_repo: "/b=c".into(), local_certs: true };
        assert_eq!(Config::parse(&c.render()).unwrap(), c);
        assert!(Config::parse("domain=git.example.com\n").is_err());
        assert!(Config::parse(&(c.render() + "other=1\n")).is_err());
    }

    #[test]
    fn env_takes_only_storage_settings() {
        let e = parse_env("# keys\nAWS_ACCESS_KEY_ID=a\nAWS_SECRET_ACCESS_KEY=\"b=c\"\n").unwrap();
        assert_eq!(e[1], ("AWS_SECRET_ACCESS_KEY".into(), "b=c".into()));
        for bad in ["PATH=/x", "LD_PRELOAD=x", "RESTIC_PASSWORD_COMMAND=x", "nonsense"] {
            assert!(parse_env(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn forgejo_listens_only_locally_and_is_closed() {
        let s = Secrets { secret_key: "k".into(), internal_token: "t".into(), jwt: "j".into() };
        let ini = app_ini("git.example.com", &s);
        for want in ["HTTP_ADDR = 127.0.0.1", "DISABLE_REGISTRATION = true", "INSTALL_LOCK = true", "ROOT_URL = https://git.example.com/"] {
            assert!(ini.contains(want), "{want}");
        }
    }
}
