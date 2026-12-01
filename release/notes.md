Korean and other text no key makes, typed into terminals too on GNOME.

- **GNOME on Wayland (Ubuntu 22.04 to 26.04):** Korean, accented letters, emoji and other text the computer's keyboard layout lacks reaches every program as typed text, terminals (GNOME's, kitty, foot, xterm, the one in VS Code) and GNOME's own dialogs too, with nothing to install there. Before, it was pasted with Ctrl+V, which a terminal does not take. It goes through IBus, the input method GNOME always runs. Where a Chinese or Japanese input method is in use on that computer, or the Hangul one set to start in Hangul, it is pasted as before.
- **One window or program shared alone on GNOME:** such text goes there only while it has the focus, as keys do. With the helper extension it went to whichever window had it.
- **A window chosen in GNOME's own sharing dialog** takes such text in terminals too, where Allow Remote Interaction was switched on.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
