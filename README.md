# ownforge

Set up your own code host on one Linux server, with HTTPS and backups that are tested.

ownforge installs [Forgejo](https://forgejo.org), a free code host with repositories, issues, pull requests, releases and packages. It then does the part that is easy to put off: an encrypted backup every night, and a weekly test that restores the latest one and starts Forgejo from it.

> **Early version.** Installing, backing up, restoring and running checks work in tests on local virtual machines. Checks have **not run on the real Ubicloud yet**. Agent access is [planned](docs/design.md). Don't make it the only copy of your code yet.

## What you need

- A fresh Ubuntu or Debian server that is used for nothing else, x64 or ARM64
- A domain name that points to it, with ports 80, 443 and 22 open
- Storage for backups **with a different provider**, such as an S3 bucket

Any provider works for the server. Running checks needs an [Ubicloud](https://www.ubicloud.com) account.

## Install

Build it with [Rust](https://rustup.rs/) 1.89 or newer, then copy it to the server:

```bash
cargo build --release
```

On the server, put your storage keys in a file, `backup.env`:

```text
AWS_ACCESS_KEY_ID=...
AWS_SECRET_ACCESS_KEY=...
```

Then, as root:

```bash
./ownforge install --domain git.example.com --admin yourname --admin-email you@example.com \
  --backup-repo s3:https://s3.example.com/your-bucket --backup-env backup.env
```

It prints your address and a one-time password. If something fails, fix it and run the same command again.

**Copy `/etc/ownforge/backup-password` somewhere safe, off the server.** Without it, nobody can open the backups, including you.

## Restore

On a fresh server, with the password file you saved:

```bash
./ownforge restore --backup-repo s3:https://s3.example.com/your-bucket \
  --backup-env backup.env --password-file backup-password
```

Then point your domain at the new server. The server's SSH host key will be new, so Git will warn people once. Turn the old server off, because both would back up to the same place.

## Checks (CI)

ownforge can start a fresh Ubicloud machine for each waiting job and delete it when the job is over.

1. In Ubicloud, create a project **used for nothing else**, and a personal access token for it.
2. Set a spending cutoff in Ubicloud.
3. On the server, put the token in a file and run:

```bash
ownforge ci-setup --project YOUR_PROJECT_ID --token-file token
```

Workflows go in `.forgejo/workflows/` and look like GitHub's, with `runs-on: ubuntu-latest`. Repositories created before this step need Actions turned on in their settings.

| Option | Default | Meaning |
|---|---|---|
| `--max-machines` | 2 | Machines running at once |
| `--job-minutes` | 60 | A machine is deleted after this long |
| `--max-minutes-per-day` | 600 | Total for all machines, counted by UTC day |
| `--size` | `standard-2` | Ubicloud machine size |
| `--location` | `eu-central-h1` | Ubicloud region |
| `--label` | `ubuntu-latest` | The `runs-on` name to answer to |

A running machine counts as its full `--job-minutes` until it ends, so the daily limit is not passed. `ownforge ci-stop` turns checks off and deletes the machines that are running.

Limits to know about:

- Jobs run on Ubuntu 24.04, directly on the machine. There are no Windows or macOS machines.
- If the server itself is down, nothing deletes the machines that are running. The spending cutoff in Ubicloud is your safety net.
- After a restore, run `ci-setup` again, and delete any old `of-` machines in Ubicloud. The cloud token is not part of the backup.

## Other commands

| Command | What it does |
|---|---|
| `ownforge status` | Shows what is running, the last backup and the last test |
| `ownforge backup` | Backs up now |
| `ownforge check` | Proves that the latest backup can be restored |

Forgejo is stopped during a backup, so that the database and repositories match. The first backup takes longest.

ownforge does not send alerts yet. Look at `ownforge status` now and then.

## Safe defaults

- Forgejo listens only on the server itself; Caddy provides HTTPS.
- Nobody can sign up. You create accounts.
- Email addresses are hidden by default, and avatars are not fetched from other sites.
- The Forgejo download must match a checksum built into ownforge.
- Backups are encrypted before they leave the server. The last 7 are kept, plus 7 daily, 5 weekly and 12 monthly.

## What has been tested

- **Tested:** Ubuntu 24.04 on ARM64, with backups to a local folder and to an S3-compatible server. Checks were tested against a stand-in for the Ubicloud API that starts real virtual machines.
- **Not tested yet:** the real Ubicloud, Debian, x64, a public domain with real certificates, large repositories, and upgrades.

Test it yourself on a throwaway server with [`tests/e2e.sh`](tests/e2e.sh).

## License

Copyright 2026 Blobicue. Licensed under the [Apache License 2.0](LICENSE).

An independent project, not affiliated with or endorsed by Forgejo, Caddy, restic or any cloud provider.
