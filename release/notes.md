Fixes for typing text the keyboard layout lacks on GNOME, and for AI agents reading a screen's controls.

- **Typing on GNOME without an input method for the text**: letters mixed with Korean, accents or other characters no key makes are pasted one part at a time; under load a part could paste the one before it. Each part now waits for GNOME to take it before it is pasted.
- **For AI agents (MCP)**: while the notice that someone connected is on screen, listing the controls of the window in front no longer takes that notice for it when no window says it has the focus.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
