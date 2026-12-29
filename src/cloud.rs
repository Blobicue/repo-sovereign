//! Starting and deleting machines. Another provider needs only these three calls.

use crate::json::{self, Json};
use crate::util::Res;
use std::io::Write;
use std::process::{Command, Stdio};

pub trait Cloud {
    /// Names of every machine in the project, whoever made it.
    fn list(&self) -> Res<Vec<String>>;
    fn create(&self, name: &str, script: &str) -> Res<()>;
    /// Deleting a machine that is already gone is not an error.
    fn delete(&self, name: &str) -> Res<()>;
}

/// A JSON request through curl. The token goes in on standard input, never on the command line.
/// Returns `None` for 404.
pub fn request(method: &str, url: &str, auth: &str, body: Option<&Json>) -> Res<Option<Json>> {
    request_within(60, method, url, auth, body)
}

/// The same with a time limit in seconds. An empty `auth` sends none.
pub fn request_within(seconds: u64, method: &str, url: &str, auth: &str, body: Option<&Json>) -> Res<Option<Json>> {
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    let mut conf = String::from("header = \"User-Agent: repo-sovereign\"\nheader = \"Accept: application/json\"\n");
    if !auth.is_empty() {
        conf += &format!("header = \"Authorization: {}\"\n", quote(auth));
    }
    if let Some(b) = body {
        conf += "header = \"Content-Type: application/json\"\n";
        conf += &format!("data-raw = \"{}\"\n", quote(&b.to_compact_string()));
    }
    let fail = |e: std::io::Error| format!("could not run curl: {e}");
    let mut child = Command::new("curl")
        .args(["-sS", "-m", &seconds.to_string(), "-K", "-", "-X", method, "-w", "\n%{http_code}", url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(fail)?;
    child.stdin.take().expect("piped").write_all(conf.as_bytes()).map_err(fail)?;
    let o = child.wait_with_output().map_err(fail)?;
    if !o.status.success() {
        return Err(format!("{method} {url}: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    let text = String::from_utf8_lossy(&o.stdout);
    let (body, code) = text.rsplit_once('\n').ok_or("curl gave no status")?;
    match code {
        "404" => Ok(None),
        c if c.starts_with('2') && body.trim().is_empty() => Ok(Some(Json::Null)),
        c if c.starts_with('2') => json::parse(body).map(Some).map_err(|e| format!("{url}: bad JSON: {e}")),
        _ => {
            let short: String = body.chars().filter(|c| !c.is_control()).take(300).collect();
            Err(format!("{method} {url}: {code} {short}"))
        }
    }
}

pub struct Ubicloud {
    pub api: String,
    pub project: String,
    pub location: String,
    pub size: String,
    pub token: String,
    /// Ubicloud insists on an SSH key. The private half was thrown away, so nobody can sign in.
    pub public_key: String,
}

impl Ubicloud {
    fn url(&self, rest: &str) -> String {
        format!("{}/project/{}/location/{}/vm{rest}", self.api, self.project, self.location)
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

impl Cloud for Ubicloud {
    fn list(&self) -> Res<Vec<String>> {
        let mut names: Vec<String> = Vec::new();
        // The list comes in pages. Missing one would mean paying for forgotten machines.
        for _ in 0..100 {
            let after = names.last().map(|n| format!("&start_after={n}")).unwrap_or_default();
            let page = request("GET", &self.url(&format!("?order_column=name&page_size=100{after}")), &self.auth(), None)?
                .ok_or("the Ubicloud project or location was not found")?;
            let items = page.get("items").and_then(|i| i.as_array()).ok_or("Ubicloud sent no machine list")?;
            let before = names.len();
            for i in items {
                let n = i.get("name").and_then(|n| n.as_str()).ok_or("Ubicloud sent a machine without a name")?;
                if !names.iter().any(|x| x == n) {
                    names.push(n.to_string());
                }
            }
            if items.is_empty() || names.len() == before {
                return Ok(names);
            }
        }
        Err("Ubicloud's machine list does not end".into())
    }

    fn create(&self, name: &str, script: &str) -> Res<()> {
        let s = |v: &str| Json::Str(v.to_string());
        let body = Json::obj([
            ("public_key", s(&self.public_key)),
            ("size", s(&self.size)),
            ("boot_image", s("ubuntu-noble")),
            ("unix_user", s("ubi")),
            ("enable_ip4", Json::Bool(true)),
            ("init_script", s(script)),
        ]);
        request("POST", &self.url(&format!("/{name}")), &self.auth(), Some(&body))?
            .map(|_| ())
            .ok_or("the Ubicloud project or location was not found".into())
    }

    fn delete(&self, name: &str) -> Res<()> {
        request("DELETE", &self.url(&format!("/{name}")), &self.auth(), None).map(|_| ())
    }
}
