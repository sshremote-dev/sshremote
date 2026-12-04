Three faults of 0.33.28, found by a review.

- **Pacing** let four times its burst out at once after any quiet moment (a full picture after a still screen), not only when a timer woke late: what it was made to prevent.
- **More than 64 connections that back up at once** through a tunnel no longer lose one: each is held to its own window, and all may fill theirs.
- **`sshremote tunnel`** took an SSH name made of six to twelve digits (also with dashes) for an ID. A name that is a computer here is that computer; an ID written apart is taken only in threes, as the window shows it. `sshremote://ID` without a relay means the usual relay, as in every other command.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
