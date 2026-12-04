Tunnels: a command for them, and what a review of 0.33.25 found.

- **Tunnels from the command line**: `sshremote tunnel ADDRESS -L PORT:HOST:PORT | -R PORT:HOST:PORT | -D PORT` keeps forwards open through an SSH computer or one reached by its ID (with its saved password or `--password`), saying their state as it changes.
- **A slow side no longer breaks a connection**: when a program takes what comes through a tunnel more slowly than it arrives (a browser that pauses a film, an upload to a slow server), the sender now waits; before, the connection was closed once 4 MB waited. A large upload no longer piles up in memory. Both computers need this version for it.
- **A port there comes back sooner** after the connection was lost: it is asked for again after ten seconds, and once more after two minutes, where it waited one to three minutes.
- **A tunnel to a computer at its login or lock screen** keeps trying until someone signs in; it was taken for refused by the person there and ended.
- **Someone who connects and leaves within half a second** is made known to the person at the computer all the same.
- Start on a tunnel that waits to try again starts it at once; a tunnel that ended no longer keeps the window in the notification area as if it were up; the row of one that failed shows when it is up again.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
