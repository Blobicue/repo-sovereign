//! Talking to the Forgejo on this server: its API, with a token that lives as long as the task,
//! and its database for what the API does not tell.

use crate::cloud::request_within;
use crate::install::{BIN, INI};
use crate::json::Json;
use crate::util::*;
use crate::DATA;

const API: &str = "http://127.0.0.1:3000/api/v1";

/// A name that is safe in a path, a URL and a database query.
pub fn plain(s: &str) -> bool {
    !s.is_empty() && s.len() <= 100 && !s.starts_with(['-', '.']) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn database() -> String {
    format!("{DATA}/data/forgejo.db")
}

/// Reads Forgejo's database. Every name that goes in must have been checked with `plain`.
pub fn sql(query: &str) -> Res<String> {
    output(as_git(&["sqlite3", "-readonly", "-cmd", ".timeout 20000", &database(), query]))
}

pub fn count(query: &str) -> Res<u64> {
    sql(query)?.parse().map_err(|_| "Forgejo's database gave no number".into())
}

/// Removes access tokens. Forgejo itself does that only for someone who types the password.
pub fn drop_tokens(which: &str) -> Res<()> {
    output(as_git(&["sqlite3", "-cmd", ".timeout 20000", &database(), &format!("delete from access_token where {which}")])).map(|_| ())
}

pub fn make_token(user: &str, name: &str, scopes: &str) -> Res<String> {
    let out = output(as_git(&[BIN, "--config", INI, "admin", "user", "generate-access-token",
        "--username", user, "--token-name", name, "--scopes", scopes, "--raw"]))?;
    let t = out.lines().last().unwrap_or("").trim();
    if t.is_empty() { Err("Forgejo gave no access token".into()) } else { Ok(t.into()) }
}

/// The spelling of a user's name. Organizations are not users.
pub fn find_user(name: &str) -> Res<String> {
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

pub fn call(token: &str, seconds: u64, method: &str, path: &str, body: Option<&Json>) -> Res<Option<Json>> {
    request_within(seconds, method, &format!("{API}{path}"), &format!("token {token}"), body)
}

/// Acting as a user, through a token that is removed at the end.
pub struct Forge {
    token: String,
    prefix: String,
    pub user: String,
}

impl Forge {
    /// `task` keeps apart the tokens of tasks that run at the same time.
    pub fn open(task: &str, user: &str, scopes: &str) -> Res<Forge> {
        let prefix = format!("repo-sovereign-{task}-");
        // Left over if an earlier run was killed.
        drop_tokens(&format!("name like '{prefix}%'"))?;
        let token = make_token(user, &format!("{prefix}{}", std::process::id()), scopes)?;
        Ok(Forge { token, prefix, user: user.into() })
    }

    pub fn call(&self, seconds: u64, method: &str, path: &str, body: Option<&Json>) -> Res<Option<Json>> {
        call(&self.token, seconds, method, path, body)
    }
}

impl Drop for Forge {
    fn drop(&mut self) {
        if let Err(e) = drop_tokens(&format!("name like '{}%'", self.prefix)) {
            eprintln!("repo-sovereign: an access token named {}... of {} was not removed: {e}", self.prefix, self.user);
        }
    }
}
