# repo-sovereign

Your code, on a server you control. Set up your own code host on one Linux server, with HTTPS and backups that are tested.

repo-sovereign installs [Forgejo](https://forgejo.org), a free code host with repositories, issues, pull requests, releases and packages. It then does the part that is easy to put off: an encrypted backup every night, and a weekly test that restores the latest one and starts Forgejo from it.

> **Early version.** Installing, backing up, restoring and running checks work in tests on local virtual machines. Checks also work on the real Ubicloud, in a short test. See [what has been tested](#what-has-been-tested) and [what is planned](docs/design.md). Don't make it the only copy of your code yet.

## What you need

- A fresh Ubuntu 24.04, Debian 12 or Debian 13 server that is used for nothing else, x64 or ARM64
- A domain name that points to it, with ports 80, 443 and 22 open
- Storage for backups **with a different provider**, such as an S3 bucket

Any provider works for the server. Running checks needs an [Ubicloud](https://www.ubicloud.com) account.

## Install

Download the program for your server, `linux-x64` or `linux-arm64`, from the [releases](https://github.com/Blobicue/repo-sovereign/releases), and check it against `SHA256SUMS`.

Or build it with [Rust](https://rustup.rs/) 1.89 or newer and copy it to the server. This build runs on every supported system; for an ARM64 server, use `aarch64` instead of `x86_64` and build on an ARM64 computer:

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl
```

On the server, put your storage keys in a file, `backup.env`:

```text
AWS_ACCESS_KEY_ID=...
AWS_SECRET_ACCESS_KEY=...
```

Then, as root:

```bash
./repo-sovereign install --domain git.example.com --admin yourname --admin-email you@example.com \
  --backup-repo s3:https://s3.example.com/your-bucket --backup-env backup.env
```

It prints your address and a one-time password. If something fails, fix it and run the same command again.

**Copy `/etc/repo-sovereign/backup-password` somewhere safe, off the server.** Without it, nobody can open the backups, including you.

## Restore

On a fresh server, with the password file you saved:

```bash
./repo-sovereign restore --backup-repo s3:https://s3.example.com/your-bucket \
  --backup-env backup.env --password-file backup-password
```

Then point your domain at the new server. The server's SSH host key will be new, so Git will warn people once. Turn the old server off, because both would back up to the same place.

## Checks (CI)

repo-sovereign can start a fresh Ubicloud machine for each waiting job and delete it when the job is over.

1. In [Ubicloud](https://console.ubicloud.com), create a project **used for nothing else**, because machines in one project can reach each other. Add a payment method, and lower the spending cutoff, which may start at $1,000.
2. On the server, run this as root. It shows you where to create an access token, asks for it without showing it, and checks it before changing anything:

```bash
repo-sovereign ci-setup
```

A new Ubicloud token can do anything in its project, so restrict it on its own page afterwards. repo-sovereign looks up, creates and deletes machines, which should need only `Vm:view`, `Vm:create` and `Vm:delete`. That list comes from Ubicloud's source code and has not been tried yet.

To replace a token, run `ci-setup` again. For scripts, use `--project` and `--token-file`.

Workflows go in `.forgejo/workflows/` and look like GitHub's, with `runs-on: ubuntu-latest`. Repositories created before this step need Actions turned on in their settings.

| Option | Default | Meaning |
|---|---|---|
| `--max-machines` | 2 | Machines running at once |
| `--job-minutes` | 60 | A machine is deleted after this long |
| `--max-minutes-per-day` | 600 | Total for all machines, counted by UTC day |
| `--size` | `standard-2` | Ubicloud machine size |
| `--location` | `eu-central-h1` | Ubicloud region |
| `--label` | `ubuntu-latest` | The `runs-on` name to answer to |

A running machine counts as its full `--job-minutes` until it ends, so the daily limit is not passed. `repo-sovereign ci-stop` turns checks off and deletes the machines that are running.

Limits to know about:

- Jobs run on Ubuntu 24.04, directly on the machine. There are no Windows or macOS machines.
- If the server itself is down, nothing deletes the machines that are running. The spending cutoff in Ubicloud is your safety net.
- After a restore, run `ci-setup` again, and delete any old `rs-` machines in Ubicloud. The cloud token is not part of the backup.

## Other commands

| Command | What it does |
|---|---|
| `repo-sovereign status` | Shows what is running, the last backup, the last test and any problems |
| `repo-sovereign backup` | Backs up now |
| `repo-sovereign check` | Proves that the latest backup can be restored |
| `repo-sovereign alerts-setup` | Sends you a message when something is wrong |
| `repo-sovereign upgrade` | Moves to newer versions |

Forgejo is stopped during a backup, so that the database and repositories match. The first backup takes longest.

## Import from GitHub

```sh
sudo repo-sovereign import-github --from OWNER --to USER          # everything OWNER has, except forks
sudo repo-sovereign import-github --from OWNER/REPO --to USER     # one repository
sudo repo-sovereign import-github --from OWNER --list             # only show what would be copied
```

`USER` is the account on your forge that will own the copies. Press Enter to sign in to GitHub: open github.com/login/device on any device, type the code you are shown, and pick the repositories that may be copied. This uses the GitHub App `repo-sovereign`, which can only read. The access ends after 8 hours; you can remove the app in your GitHub settings before that.

You can also paste a token, use `--token-file`, or go on without either for public repositories. Without either, GitHub allows only 60 requests an hour, so a copy can wait silently for up to an hour before it goes on. `--client-id` signs in through a GitHub App of your own.

- Copied: code, branches, tags, wiki, issues, pull requests, comments, labels, milestones, and releases with their files.
- Not copied: secrets, webhooks, deploy keys, branch protection, discussions, projects and packages.
- **Copies are private**, also when the original is public. `--keep-public` keeps public repositories public.
- **Actions are off in the copies**, so that an old workflow does not publish something or cost money. Read the workflows, then turn Actions on in the repository's settings.
- Afterwards each copy is compared with GitHub: every branch and tag, and the number of issues, pull requests, releases and release files. Comments are not compared.
- Without a token, GitHub allows 60 requests an hour. That is enough for one or two small repositories. With one it is 5,000; a large import then pauses and goes on by itself.
- If it is interrupted, run it again. It skips what is done and repairs what is not.

It is a one-time copy. Later changes on GitHub do not follow.

## Coding agents

```sh
sudo repo-sovereign agent-setup --repos OWNER/REPO,OWNER/REPO
```

This makes an account named `agent` that can reach only these repositories, and shows how to connect your agent to it with [repo-gate-mcp](https://github.com/Blobicue/repo-gate-mcp). The agent works on its own branches and opens pull requests. You merge them.

Forgejo itself enforces the limits, so they hold even if the agent uses its token in another way:

- It sees no other repository, not even a public one, and cannot make or fork any.
- It cannot push to the default branch, merge into it or delete it. If that branch has no protection yet, repo-sovereign adds a rule that lets you and your collaborators go on as before.
- Afterwards repo-sovereign signs in as the agent and checks this. If something is not right, the agent gets no access.

What it can do: change every branch that is not protected, and make tags. **If Actions are on, it can also change a workflow on its own branch and so read that repository's Actions secrets.** Keep valuable secrets out of repositories that an agent can write to.

`--read-only` lets it only read. `--name` makes a second agent. Run it again with the full list to change the repositories; this also replaces the token. `sudo repo-sovereign agent-remove` ends all access at once.

## Alerts

`sudo repo-sovereign alerts-setup` asks for two addresses. Both are optional, but use both if you can:

- **Alerts:** an [ntfy](https://ntfy.sh) topic, or a Discord or Slack webhook. You get a message when Forgejo or HTTPS is down, a backup or its test fails or is overdue, the disk is almost full, or machines for checks cannot start. You also hear when it is solved, and once a day while it is not.
- **Heartbeat:** an address from a service such as [healthchecks.io](https://healthchecks.io), called every 10 minutes while all is well. That service warns you when the calls stop. It is the only one of the two that works when the whole server is gone.

Messages contain your domain and the kind of problem, never repository names or error details. Anyone who knows a public ntfy topic can read it, so choose a long random name.

## If you are locked out

Ten wrong passwords or tokens within 10 minutes block an address from the website for 15 minutes, and longer each time. SSH keeps working. To lift it at once, run this on the server:

```bash
sudo fail2ban-client unban YOUR_ADDRESS
```

## Upgrades

Get the newer repo-sovereign, then run it on the server:

```sh
sudo ./repo-sovereign upgrade
```

It makes a backup and tests it before changing anything. If the new Forgejo does not start, the old version and its data come back by themselves. Your forge is offline for part of the upgrade. A lost connection does not stop it.

Each repo-sovereign release installs one exact Forgejo version, so security fixes reach you only through a new repo-sovereign release. `repo-sovereign status` says when one is out, and so does one message if you have set up alerts. For this, your server asks GitHub for the latest release once a day. To stop that: `sudo touch /etc/repo-sovereign/no-update-check`.

Updates for Ubuntu or Debian itself, and for Caddy and fail2ban, come from your system.

## Safe defaults

- Forgejo listens only on the server itself; Caddy provides HTTPS.
- Nobody can sign up. You create accounts.
- Email addresses are hidden by default, and avatars are not fetched from other sites.
- The Forgejo download must match a checksum built into repo-sovereign.
- Backups are encrypted before they leave the server. The last 7 are kept, plus 7 daily, 5 weekly and 12 monthly.

## What has been tested

- **Tested on local virtual machines:** Ubuntu 24.04, Debian 12 and Debian 13 on ARM64, with backups to a local folder and to an S3-compatible server, and checks against a stand-in for Ubicloud.
- **Tested on Ubicloud:** installing on x64 with a public address and a real certificate, a few small jobs, and `ci-stop`. A small job took about 45 seconds from starting its machine to deleting it.
- **Upgrades tested on local virtual machines:** Forgejo 15.0.14 to 15.0.15 and 15 to 17, a new version that crashes, a failure after the database had changed, and a connection lost halfway.
- **Import tested on local virtual machines:** two small public repositories from GitHub, with issues, a pull request and release files between them; Forgejo killed, the import stopped and the connection lost during a copy; an incomplete copy.
- **Browser sign-in tested:** one small private repository, picked in the GitHub App.
- **Agent accounts tested on local virtual machines:** the limits above, attacked with the agent's own token through the API and git; and the printed Linux commands with repo-gate-mcp 0.1.2.
- **Stress tested on local virtual machines:** 20 people pushing at once, 100 readers, constant pushes during 20 backups in a row, a full disk, and power cuts during pushes, new issues and backups. After 8 power cuts, no repository or database was damaged and every issue was there. In one of them the last push before the cut was missing on the server; pushing again brings it back.
- **Attacked on local virtual machines:** as an outsider, as a member against another member's private repository, through SSH, and by guessing passwords. Nothing got through.
- **Not tested yet:** importing issues and pull requests from a private repository, and with a pasted token; wikis and Git LFS in imports; Debian on x64, checks over a longer time, large repositories, and alerts through the real ntfy, Discord, Slack or healthchecks.io.

Test it yourself on a throwaway server with [`tests/e2e.sh`](tests/e2e.sh) and [`tests/stress.sh`](tests/stress.sh). [`tests/power-cuts.sh`](tests/power-cuts.sh) cuts the power of a virtual machine during pushes.

## License

Copyright 2026 Blobicue. Licensed under the [Apache License 2.0](LICENSE).

An independent project, not affiliated with or endorsed by Forgejo, Caddy, restic or any cloud provider.
