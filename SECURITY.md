# Security

repo-sovereign runs as root and looks after your code, so reports are very welcome. Please report privately: open the **Security** tab and choose **Report a vulnerability**. Don't include real passwords, keys or private code.

Known limits:

- Anyone with root on the server can read everything, including the backup password and storage keys.
- Those storage keys can also delete backups. Turn on versioning or object lock at your storage provider if it offers them.
- The server also holds the cloud token for checks, and a Forgejo administrator token that is used to register runners.
- Ten wrong passwords or tokens within 10 minutes block an address from the website for 15 minutes, and longer each time. Someone with many addresses can still guess, so use a long password and turn on two-factor sign-in.
- Anyone can see the names of the accounts on your forge, but not private repositories.
- repo-sovereign does not set up a firewall or install system updates.
