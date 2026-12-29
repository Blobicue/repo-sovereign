//! Finding out that a newer repo-sovereign is out. It asks GitHub for this project's latest
//! release at most once a day, sends nothing about this server, and installs nothing.

use crate::cloud::request_within;
use crate::util::*;
use crate::{ETC, STATE};
use std::fs;
use std::time::SystemTime;

const LATEST: &str = "https://api.github.com/repos/Blobicue/repo-sovereign/releases/latest";
pub const PAGE: &str = "https://github.com/Blobicue/repo-sovereign/releases";

/// `1.2.3` or `v1.2.3`, and nothing else.
fn version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.trim().strip_prefix('v').unwrap_or(text.trim()).split('.').map(|p| p.parse::<u64>().ok());
    let v = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(v)
}

fn newer(latest: &str, own: &str) -> Option<String> {
    let (l, o) = (version(latest)?, version(own)?);
    (l > o).then(|| format!("{}.{}.{}", l[0], l[1], l[2]))
}

/// The newer version, if one is known. Being offline is not an error.
pub fn available() -> Option<String> {
    if exists(&format!("{ETC}/no-update-check")) {
        return None;
    }
    let path = format!("{STATE}/latest-version");
    let fresh = fs::metadata(&path).ok().and_then(|m| m.modified().ok()).and_then(|t| SystemTime::now().duration_since(t).ok()).is_some_and(|a| a.as_secs() < 23 * 3600);
    if !fresh {
        // Written even without an answer, so that a failing server is not asked again and again.
        let answer = request_within(10, "GET", LATEST, "", None).ok().flatten();
        let tag = answer.as_ref().and_then(|j| j.get("tag_name")).and_then(|t| t.as_str()).filter(|t| version(t).is_some());
        let old = fs::read_to_string(&path).unwrap_or_default();
        let _ = write_file(&path, 0o600, tag.unwrap_or(&old));
    }
    newer(&fs::read_to_string(&path).ok()?, env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn only_a_higher_version_counts() {
        assert_eq!(newer("v0.10.0", "0.9.9").as_deref(), Some("0.10.0"));
        assert_eq!(newer("1.0.0\n", "0.9.9").as_deref(), Some("1.0.0"));
        for old in ["v0.9.9", "0.9.8", "", "v1", "1.0.0-rc1", "1.0.0.0", "x.y.z", "v1.0.0; rm"] {
            assert_eq!(newer(old, "0.9.9"), None, "{old}");
        }
    }
}
