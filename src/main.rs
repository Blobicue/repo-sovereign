//! ownforge: set up your own code host on one Linux server, with backups that are tested.

mod backup;
mod config;
mod install;
mod util;

use util::Res;

pub const DATA: &str = "/var/lib/forgejo";
pub const ETC: &str = "/etc/ownforge";
pub const STATE: &str = "/var/lib/ownforge";
pub const MARK: &str = "# Managed by ownforge";

const HELP: &str = "ownforge: set up your own code host on one Linux server

Run as root on a fresh Ubuntu or Debian server.

  ownforge install --domain NAME --admin USER --admin-email EMAIL --backup-repo REPO
                   [--backup-env FILE] [--local-certs]
      Set up Forgejo, HTTPS and a nightly encrypted backup.

  ownforge restore --backup-repo REPO --password-file FILE [--backup-env FILE]
      Rebuild the whole server from its latest backup, on a fresh server.

  ownforge backup     Back up now
  ownforge check      Prove that the latest backup can be restored
  ownforge status     Show what is running and how old the last backup is

REPO is a restic repository, such as s3:https://HOST/BUCKET. Storage keys go in the
--backup-env file as NAME=value lines. --local-certs is for testing without a real domain.";

/// Options as (name, value) pairs. Unknown, repeated and incomplete options are errors.
fn options(args: &[String], takes: &[&str], flags: &[&str]) -> Res<Vec<(String, String)>> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let v = if flags.contains(&a.as_str()) {
            String::new()
        } else if takes.contains(&a.as_str()) {
            it.next().filter(|v| !v.starts_with("--")).ok_or(format!("{a} needs a value"))?.clone()
        } else {
            return Err(format!("unknown option: {a}"));
        };
        if out.iter().any(|(k, _)| k == a) {
            return Err(format!("{a} was given twice"));
        }
        out.push((a.clone(), v));
    }
    Ok(out)
}

fn get(o: &[(String, String)], name: &str) -> Option<String> {
    o.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
}

fn need(o: &[(String, String)], name: &str) -> Res<String> {
    get(o, name).ok_or(format!("{name} is required"))
}

fn go(args: &[String]) -> Res<()> {
    let Some(command) = args.first() else {
        println!("{HELP}");
        return Ok(());
    };
    let rest = &args[1..];
    match command.as_str() {
        "help" | "--help" | "-h" => println!("{HELP}"),
        "version" | "--version" | "-V" => println!("ownforge {}", env!("CARGO_PKG_VERSION")),
        "install" => {
            let o = options(
                rest,
                &["--domain", "--admin", "--admin-email", "--backup-repo", "--backup-env"],
                &["--local-certs"],
            )?;
            let c = config::Config {
                domain: config::check_domain(&need(&o, "--domain")?)?,
                backup_repo: config::check_repo(&need(&o, "--backup-repo")?)?,
                local_certs: get(&o, "--local-certs").is_some(),
            };
            let admin = config::check_user(&need(&o, "--admin")?)?;
            let email = need(&o, "--admin-email")?;
            if !email.contains('@') || email.starts_with('-') {
                return Err("--admin-email is not an email address".into());
            }
            install::install(&c, &admin, &email, get(&o, "--backup-env"))?;
        }
        "restore" => {
            let o = options(rest, &["--backup-repo", "--password-file", "--backup-env"], &[])?;
            install::restore(
                &config::check_repo(&need(&o, "--backup-repo")?)?,
                &need(&o, "--password-file")?,
                get(&o, "--backup-env"),
            )?;
        }
        "backup" | "check" | "status" => {
            options(rest, &[], &[])?;
            install::need_root()?;
            match command.as_str() {
                "backup" => backup::backup()?,
                "check" => backup::check()?,
                _ => backup::status()?,
            }
        }
        other => return Err(format!("unknown command: {other}. Try: ownforge help")),
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = go(&args) {
        eprintln!("ownforge: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn options_are_strict() {
        let o = options(&a("--domain x --local-certs"), &["--domain"], &["--local-certs"]).unwrap();
        assert_eq!(get(&o, "--domain").as_deref(), Some("x"));
        for bad in ["--domain", "--domain --local-certs", "--nope", "--domain x --domain y", "x"] {
            assert!(options(&a(bad), &["--domain"], &["--local-certs"]).is_err(), "{bad}");
        }
    }
}
