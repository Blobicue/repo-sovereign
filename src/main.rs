//! repo-sovereign: set up your own code host on one Linux server, with backups that are tested.

mod agent;
mod backup;
mod ci;
mod cloud;
mod config;
mod forge;
mod guard;
mod import;
mod install;
mod json;
mod locks;
mod signin;
mod update;
mod upgrade;
mod util;
mod watch;

use util::Res;

pub const DATA: &str = "/var/lib/forgejo";
pub const ETC: &str = "/etc/repo-sovereign";
pub const STATE: &str = "/var/lib/repo-sovereign";
pub const MARK: &str = "# Managed by repo-sovereign";

const HELP: &str = "repo-sovereign: set up your own code host on one Linux server

Run as root on a fresh Ubuntu or Debian server.

  repo-sovereign install --domain NAME --admin USER --admin-email EMAIL --backup-repo REPO
                         [--backup-env FILE] [--local-certs]
      Set up Forgejo, HTTPS and a nightly encrypted backup.

  repo-sovereign restore --backup-repo REPO --password-file FILE [--backup-env FILE]
      Rebuild the whole server from its latest backup, on a fresh server.

  repo-sovereign backup     Back up now
  repo-sovereign check      Prove that the latest backup can be restored
  repo-sovereign status     Show what is running, the last backup and any problems
  repo-sovereign upgrade    Move to the versions this repo-sovereign knows. Backs up first; undoes itself on failure
  repo-sovereign alerts-setup [--alert-url-file FILE] [--heartbeat-url-file FILE]
      Get a message when something is wrong. Asks for the addresses if they are not given.

  repo-sovereign import-github --from OWNER[/REPO] --to USER [--token-file FILE] [--keep-public] [--list]
      Copy repositories from GitHub with their issues, pull requests and releases, and check
      the copies. USER here will own them. Copies are private unless --keep-public is given.
      --client-id ID signs in through your own GitHub App.
      --list only shows what would be copied. Running it again skips what is already here.

  repo-sovereign agent-setup --repos OWNER/REPO[,OWNER/REPO] [--name agent] [--read-only]
      Make an account for a coding agent that reaches only these repositories and cannot change
      their default branch, and show how to connect it. --repos is always the full list.
  repo-sovereign agent-remove [--name agent]    End an agent's access

Checks (CI) on a fresh Ubicloud machine per job, deleted afterwards:

  repo-sovereign ci-setup [--project ID] [--token-file FILE] [--location eu-central-h1]
                          [--size standard-2] [--label ubuntu-latest] [--max-machines 2]
                          [--max-minutes-per-day 600] [--job-minutes 60]
      Asks for the project and token if they are not given.
  repo-sovereign ci-stop    Stop starting machines, and delete the ones that are running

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
        "version" | "--version" | "-V" => println!("repo-sovereign {}", env!("CARGO_PKG_VERSION")),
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
        "ci-setup" => {
            let o = options(
                rest,
                &["--project", "--token-file", "--location", "--size", "--label", "--max-machines",
                  "--max-minutes-per-day", "--job-minutes", "--api"],
                &[],
            )?;
            install::need_root()?;
            let or = |k: &str, d: &str| get(&o, k).unwrap_or(d.into());
            ci::setup(
                &[
                    ("api", or("--api", "https://api.ubicloud.com")),
                    ("project", get(&o, "--project").unwrap_or_default()),
                    ("location", or("--location", "eu-central-h1")),
                    ("size", or("--size", "standard-2")),
                    ("label", or("--label", "ubuntu-latest")),
                    ("max_machines", or("--max-machines", "2")),
                    ("max_minutes_per_day", or("--max-minutes-per-day", "600")),
                    ("job_minutes", or("--job-minutes", "60")),
                ],
                get(&o, "--token-file"),
            )?;
        }
        "import-github" => {
            let o = options(rest, &["--from", "--to", "--token-file", "--client-id"], &["--list", "--keep-public"])?;
            let from = need(&o, "--from")?;
            install::need_root()?;
            import::start(&from, get(&o, "--to"), get(&o, "--token-file"), get(&o, "--client-id"), get(&o, "--list").is_some(), get(&o, "--keep-public").is_some())?;
        }
        "clear-locks" => {
            options(rest, &[], &[])?;
            locks::clear()?;
        }
        "import-now" => {
            let o = options(rest, &["--from", "--to"], &["--keep-public"])?;
            install::need_root()?;
            import::import_now(&need(&o, "--from")?, &need(&o, "--to")?, get(&o, "--keep-public").is_some())?;
        }
        "agent-setup" => {
            let o = options(rest, &["--repos", "--name"], &["--read-only"])?;
            let repos = need(&o, "--repos")?;
            install::need_root()?;
            agent::setup(&get(&o, "--name").unwrap_or("agent".into()), &repos, get(&o, "--read-only").is_some())?;
        }
        "agent-remove" => {
            let o = options(rest, &["--name"], &[])?;
            install::need_root()?;
            agent::remove(&get(&o, "--name").unwrap_or("agent".into()))?;
        }
        "alerts-setup" => {
            let o = options(rest, &["--alert-url-file", "--heartbeat-url-file"], &[])?;
            install::need_root()?;
            watch::setup(get(&o, "--alert-url-file"), get(&o, "--heartbeat-url-file"))?;
        }
        "backup" | "check" | "status" | "upgrade" | "upgrade-now" | "watch" | "ci-stop" | "ci-run" => {
            options(rest, &[], &[])?;
            install::need_root()?;
            match command.as_str() {
                "backup" => backup::backup()?,
                "check" => backup::check()?,
                "upgrade" => upgrade::start()?,
                "upgrade-now" => upgrade::upgrade()?,
                "watch" => watch::watch()?,
                "ci-stop" => ci::stop()?,
                "ci-run" => ci::run_forever()?,
                _ => backup::status()?,
            }
        }
        other => return Err(format!("unknown command: {other}. Try: repo-sovereign help")),
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = go(&args) {
        eprintln!("repo-sovereign: {e}");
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
