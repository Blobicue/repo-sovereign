//! Slows down password guessing: fail2ban blocks an address for a while after too many failures.

use crate::util::*;

const FILTER: &str = "/etc/fail2ban/filter.d/repo-sovereign.conf";
const JAIL: &str = "/etc/fail2ban/jail.d/repo-sovereign.local";

/// Only the request log is read. The line "Failed authentication attempt for NAME from ADDRESS"
/// contains a name that the attacker chose, and so could be used to get someone else blocked.
/// A failed sign-in page answers 200, and a good one 303. Git always asks once without a password,
/// but that 401 comes from another place in Forgejo and does not count.
const FILTER_TEXT: &str = r"# Managed by repo-sovereign
[Definition]
_line = ^\s*\S+ forgejo\[\d+\]: router: completed
failregex = %(_line)s POST /user/(?:login|two_factor|two_factor/scratch)(?:\?\S*)? for \[?<ADDR>\]?:\d+, 200 OK in 
            %(_line)s \S+ \S+ for \[?<ADDR>\]?:\d+, 401 Unauthorized in \S+ @ \S+\((?:web\.Routes\.webAuth|shared\.Middlewares\.apiAuthentication)\)$
journalmatch = _SYSTEMD_UNIT=forgejo.service
";

/// Only the web ports are blocked, so the owner can still get in over SSH. The SSH jail that comes
/// with Debian is off: it would block people whose computer offers several keys before the right one.
const JAIL_TEXT: &str = "# Managed by repo-sovereign
[sshd]
enabled = false

[repo-sovereign]
enabled = true
backend = systemd
filter = repo-sovereign
banaction = nftables[type=multiport]
port = 80,443
protocol = tcp,udp
maxretry = 10
findtime = 10m
bantime = 15m
bantime.increment = true
bantime.maxtime = 1d
";

pub fn set_up() -> Res<()> {
    if !exists("/usr/bin/fail2ban-client") {
        crate::install::apt(&["update"])?;
        crate::install::apt(&["install", "-y", "fail2ban", "nftables"])?;
    }
    write_file(FILTER, 0o644, FILTER_TEXT)?;
    write_file(JAIL, 0o644, JAIL_TEXT)?;
    run(cmd("systemctl", &["enable", "-q", "fail2ban"]))?;
    run(cmd("systemctl", &["restart", "fail2ban"]))?;
    for _ in 0..20 {
        if blocked().is_some() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    Err("the block against password guessing did not start. See: journalctl -u fail2ban".into())
}

/// How many addresses are blocked now. None if nothing is guarding.
pub fn blocked() -> Option<u64> {
    let text = output(cmd("fail2ban-client", &["status", "repo-sovereign"])).ok()?;
    count(&text)
}

fn count(text: &str) -> Option<u64> {
    text.lines().find_map(|l| l.split_once("Currently banned:"))?.1.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn reads_the_number_of_blocked_addresses() {
        assert_eq!(count("Status\n|- Filter\n`- Actions\n   |- Currently banned:\t2\n   `- Total banned:\t5"), Some(2));
        assert_eq!(count("Sorry but the jail 'repo-sovereign' does not exist"), None);
    }
}
