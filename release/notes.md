Small fixes to the record of visits and to remote access at the login screen.

- **The record of visits**, once it grows past its size, keeps its newest visits when it is cut, also when a long record was grown far past it or a name in another script sits where it is cut.
- **At the login screen**, root's copy reads a person's very long settings file up to its last whole line, keeps a preference it was told to drop out for that run even when it cannot write it down, and makes its own folder again should it be taken away while it runs.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
