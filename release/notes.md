Typing through IBus when ibus-daemon is slow or hangs (GNOME, X11 desktops with IBus).

- **A hung ibus-daemon** made every text (Korean, accented letters, emoji, what an AI types) wait two to three seconds; now the first waits about a second and the next ones go another way at once, until it answers again.
- **A slow ibus-daemon** that took a text but was late to say so could get it a second time by another way; it is now taken as typed.
- The process that types through IBus keeps to the time the program waits for it, so it is no longer ended in the middle of talking to IBus.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
