# Design

## Goal

One person can run their own code host, checks included, and get it back after losing the server.

## Rules

1. **A backup counts only after a restore has worked.** Installation fails if its first backup cannot be restored.
2. **Fresh servers only.** repo-sovereign refuses to replace anything it did not create.
3. **Use proven parts.** Forgejo, Caddy, restic and systemd do the work; repo-sovereign connects them.
4. **Any provider.** Cloud-specific code is limited to starting CI machines.
5. **No external crates,** so the program that runs as root stays easy to review.

## Steps

| Step | What | State |
|---|---|---|
| 1 | Install, HTTPS, backup, tested restore | Works |
| 2 | CI: a fresh machine for each job, deleted afterwards | Works, also in a short test on Ubicloud |
| 3 | Agent access through [repo-gate-mcp](https://github.com/Blobicue/repo-gate-mcp), and import from GitHub | Works |
| 4 | Code search, secret scanning, dependency alerts | Planned |

Upgrades and alerts work. repo-sovereign also says when a newer version of itself is out, but never installs it alone.

**Upgrades** take a tested backup, then a second one with Forgejo stopped, and only then replace anything. Going back restores that second backup, because a newer Forgejo changes the database in ways the older one may not accept. The upgrade runs as a systemd service of its own.

**Alerts** come from a timer that looks at results, such as the age of the last backup, so a job that was killed or never ran is noticed too. A server cannot report its own death; the heartbeat is for that.

## How the backup test works

`repo-sovereign check` restores the latest backup to a temporary folder, checks the database, and runs `git fsck` on every repository. It then starts Forgejo from the restored files, in a separate view of the disk and with no network. The live server keeps running, and the copy cannot send mail or call webhooks. The test needs enough free disk space for a second copy.

## How checks work

`repo-sovereign ci-run` is a small service on the server. Every few seconds it compares Forgejo's list of waiting and running jobs with the list of machines at the cloud provider.

- **A waiting job without a machine** gets one, if the limits allow. The machine registers as a one-job runner for exactly that job.
- **A machine whose job is over, or that has reached its time limit,** is deleted.

Everything needed to clean up is in the machine's name: forge, runner, job, attempt and start time. A crash or restart therefore cannot orphan a machine, and machines with any other name are never touched.

**Cost.** Each machine is written to a ledger before it is created, and counts in full until it is deleted. If the ledger cannot be read, nothing new starts, but clean-up continues. A job whose machine fails three times is given up.

**Untrusted code.** Each job has a machine to itself, with full rights on it. The machine never receives the cloud token or a Forgejo administrator token. Machines in one Ubicloud project can reach each other over a private network, which is why the project should be used for nothing else.

**Another provider** needs three functions: list, create and delete. See `src/cloud.rs`.
