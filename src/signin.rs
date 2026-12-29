//! Signing in to GitHub in a browser on any device, with a short code (RFC 8628). It uses a GitHub
//! App that may only read, and only the repositories its user picks. There is no client secret.

use crate::ci::ask;
use crate::cloud::request_within;
use crate::json::Json;
use crate::util::Res;
use std::time::Duration;

/// repo-sovereign's own GitHub App. Both values are public. Empty until the app is registered.
const CLIENT_ID: &str = "";
const APP: &str = "";

const CODE_URL: &str = "https://github.com/login/device/code";
const TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
/// Always this address, never one from an answer, because the user is told to trust it.
const PAGE: &str = "https://github.com/login/device";

/// The app to use: the given one, or repo-sovereign's own if there is one.
pub fn client(given: Option<String>) -> Res<Option<String>> {
    let id = given.unwrap_or(CLIENT_ID.into());
    if id.is_empty() {
        Ok(None)
    } else if id.len() <= 40 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.') {
        Ok(Some(id))
    } else {
        Err("--client-id is not the client ID of a GitHub App".into())
    }
}

fn text<'a>(j: &'a Json, key: &str) -> Option<&'a str> {
    j.get(key).and_then(|v| v.as_str()).filter(|t| !t.is_empty())
}

/// Printable, so that an answer cannot move the cursor or change the screen.
fn printable(t: &str) -> bool {
    t.len() <= 4096 && t.bytes().all(|b| b.is_ascii_graphic())
}

type Post<'a> = dyn FnMut(&str, &Json) -> Res<Option<Json>> + 'a;

fn device_flow(client: &str, post: &mut Post, wait: &mut dyn FnMut(u64)) -> Res<String> {
    let s = |v: &str| Json::Str(v.into());
    let start = post(CODE_URL, &Json::obj([("client_id", s(client))]))?.ok_or("GitHub does not know this app")?;
    if text(&start, "error") == Some("device_flow_disabled") {
        return Err("device sign-in is turned off in this GitHub App's settings".into());
    }
    let (Some(device), Some(code)) = (text(&start, "device_code"), text(&start, "user_code").filter(|c| c.len() <= 20 && printable(c))) else {
        return Err("GitHub gave no sign-in code".into());
    };
    let number = |k: &str, d: u64| start.get(k).and_then(|v| v.as_u64()).unwrap_or(d);
    let mut left = number("expires_in", 900).min(900);
    let mut interval = number("interval", 5).clamp(5, 60);
    println!("\n  1. On any device, open {PAGE}\n  2. Type this code:  {code}\n\nWaiting for you. Press Ctrl-C to stop.");

    let ask = Json::obj([("client_id", s(client)), ("device_code", s(device)), ("grant_type", s("urn:ietf:params:oauth:grant-type:device_code"))]);
    while left > interval {
        wait(interval);
        left -= interval;
        // A short network failure is no reason to make the user start again.
        let Ok(Some(answer)) = post(TOKEN_URL, &ask) else { continue };
        if let Some(t) = text(&answer, "access_token") {
            return if printable(t) { Ok(t.into()) } else { Err("GitHub sent a strange token".into()) };
        }
        match text(&answer, "error") {
            Some("authorization_pending") => {}
            Some("slow_down") => interval += 5,
            Some("access_denied") => return Err("the sign-in was refused on GitHub".into()),
            Some("expired_token") => break,
            _ => return Err("GitHub did not accept the sign-in".into()),
        }
    }
    Err("the code has expired; run this again".into())
}

/// Returns a token that reads the repositories the user picked. GitHub ends it after 8 hours.
pub fn sign_in(client: &str) -> Res<String> {
    let token = device_flow(client, &mut |url, body| request_within(30, "POST", url, "", Some(body)), &mut |s| std::thread::sleep(Duration::from_secs(s)))?;
    let auth = format!("Bearer {token}");
    let installed = || -> Res<bool> {
        let j = request_within(30, "GET", "https://api.github.com/user/installations", &auth, None)?;
        Ok(j.and_then(|j| j.get("total_count").and_then(|n| n.as_u64())).unwrap_or(0) > 0)
    };
    println!("Signed in.");
    while !installed()? {
        let page = if client == CLIENT_ID { format!("https://github.com/apps/{APP}/installations/new") } else { "your app's page, under Install App".into() };
        println!("\nNow choose what may be copied. The app can only read.\n\n  Open {page}\n  Pick the repositories, and press Install\n");
        ask("Press Enter when that is done: ")?;
    }
    Ok(token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse;

    /// Plays GitHub. Returns the outcome and how long was waited each time.
    fn play(answers: &[&str]) -> (Res<String>, Vec<u64>) {
        let mut it = answers.iter();
        let mut waits = Vec::new();
        let r = device_flow("Iv1", &mut |_, _| match it.next() {
            None | Some(&"down") => Err("no network".into()),
            Some(a) => Ok(Some(parse(a)?)),
        }, &mut |s| waits.push(s));
        (r, waits)
    }

    const START: &str = r#"{"device_code":"d","user_code":"ABCD-1234","verification_uri":"https://evil.example","expires_in":60,"interval":5}"#;

    #[test]
    fn waits_until_the_user_agrees() {
        let (r, w) = play(&[START, r#"{"error":"authorization_pending"}"#, "down", r#"{"error":"slow_down"}"#, r#"{"access_token":"ghu_x"}"#]);
        assert_eq!((r.unwrap().as_str(), w), ("ghu_x", vec![5, 5, 5, 10]));
    }

    #[test]
    fn ends_when_it_should() {
        assert!(play(&[START, r#"{"error":"access_denied"}"#]).0.unwrap_err().contains("refused"));
        assert!(play(&[START, r#"{"error":"expired_token"}"#]).0.unwrap_err().contains("expired"));
        assert!(play(&[START, r#"{"error":"something"}"#]).0.is_err());
        assert!(play(&[r#"{"error":"device_flow_disabled"}"#]).0.unwrap_err().contains("turned off"));
        assert!(play(&[r#"{"device_code":"d","user_code":"\u001b[2J"}"#]).0.is_err());
        let (r, w) = play(&[START]);
        assert!(r.unwrap_err().contains("expired") && w.len() == 11);
    }

    #[test]
    fn client_ids() {
        assert_eq!(client(Some("Iv23abcDEF".into())).unwrap().unwrap(), "Iv23abcDEF");
        assert!(client(Some("a b".into())).is_err());
    }
}
