What a review of 0.33.27 found, and slow links.

- **The pacing of 0.33.27** no longer uses up its allowance while nothing is sent (a frame or a key after a quiet moment could go out a packet a millisecond), and keeps its rate on a system whose timers are coarse (Windows).
- **`sshremote tunnel`** started with `nohup` stays up when the terminal closes; it takes an ID of any length and an address as the window writes it; stopped, a tunnel by ID is closed at the other computer before the command ends.
- **On a slow link**, the person at the computer is told what a connection that only forwards does from the start: its first word is waited for longer (up to a second and a half; other connections say theirs at once and wait no longer than before).
- A viewer that says it counts what is written is held to its window by the computer too.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
