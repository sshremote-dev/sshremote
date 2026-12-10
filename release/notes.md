AI agents can now read and operate a Mac's controls, and fixes for typing on GNOME and for agents on Linux.

- **For AI agents (MCP) on a Mac**: the controls of the window in front can be listed and used by number (press, put text in, bring another window forward), and the Mac's programs listed and started, as on Windows and Linux. A program started where it cannot be shown alone (a Mac without Metal) is brought to the front.
- **Typing on GNOME without an input method for the text**: letters mixed with Korean, accents or other characters no key makes are pasted one part at a time; under load a part could paste the one before it. Each part now waits until GNOME says it took it.
- **For AI agents on Linux**: sharing one window keeps the list of controls to that window by its program's process, also when two windows have the same title; the notice that someone connected is no longer taken for the window in front.
- A program started for an agent where windows cannot be listed is answered after a moment rather than after 20 seconds.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
