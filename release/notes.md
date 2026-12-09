Remote access at the login screen keeps what it writes in a folder of its own, never in the person's settings folder.

- **At the login screen and on a locked screen** (Linux, macOS), the copy of remote access that runs as root on a person's settings now only reads their settings: what it writes (visits, recordings, the record of a one-time password used, devices trusted, keys pinned) goes to a folder of root's own for that person (`/var/lib/sshremote` on Linux, `/Library/Application Support/SSH Remote` on macOS), which only they and root can find. The person's own copy reads what root changed there with their settings, and keeps it when it next saves them.
- **A used one-time password** is refused once its minute is over at either copy, whichever replaces it; the person's copy replaces one used at the login screen a minute after. A viewer let in at the login screen who comes back within the minute, after the desktop opened, is let in again.
- **Each one-time password** is counted on its own: a session in with one keeps no other used one open.
- **Login-screen recordings** are listed with the others in the settings and by `sshremote remote-access status`.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
