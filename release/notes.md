Port forwarding to a computer reached by its ID (also what "Remote Desktop (RDP)" opens).

- **No screen is sent** to a connection that only forwards a port; before, the pictures were sent and thrown away.
- **The person at that computer is told so**: the window or notification there says a port of the computer is used (and which) and the screen is not shown, where it said the screen was seen.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
