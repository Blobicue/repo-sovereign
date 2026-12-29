# Design

## Goal

One person can run their own code host, checks included, and get it back after losing the server.

## Rules

1. **A backup counts only after a restore has worked.** Installation fails if its first backup cannot be restored.
2. **Fresh servers only.** ownforge refuses to replace anything it did not create.
3. **Use proven parts.** Forgejo, Caddy, restic and systemd do the work; ownforge connects them.
4. **Any provider.** Cloud-specific code is limited to starting CI machines.
5. **No external crates,** so the program that runs as root stays easy to review.

## Steps

| Step | What | State |
|---|---|---|
| 1 | Install, HTTPS, backup, tested restore | Works |
| 2 | CI: a fresh machine for each job, deleted afterwards | Planned |
| 3 | Agent access through [repo-gate-mcp](https://github.com/Blobicue/repo-gate-mcp), and import from GitHub | Planned |
| 4 | Code search, secret scanning, dependency alerts | Planned |

Also needed before 1.0: upgrades that back up first, and an alert when a backup or test fails.

## How the backup test works

`ownforge check` restores the latest backup to a temporary folder, checks the database, and runs `git fsck` on every repository. It then starts Forgejo from the restored files, in a separate view of the disk and with no network. The live server keeps running, and the copy cannot send mail or call webhooks. The test needs enough free disk space for a second copy.

## Step 2 outline

A dispatcher watches Forgejo for waiting jobs, starts a machine, registers a one-job runner and deletes the machine afterwards. Ubicloud comes first, behind a small interface so other providers can be added.

- **Untrusted code:** a job never shares a machine with another job or with Forgejo, and never sees the cloud key.
- **Cost:** a limit on machines at once and on spending per day, a time limit per job, and a regular clean-up of machines nobody is using.
