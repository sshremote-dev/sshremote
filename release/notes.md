Text an AI types goes in as written, whatever input method the computer has on.

- **AI agents typing (MCP `type`) into a computer with a Korean, Japanese, Chinese or other input method on:** the text went in as keys, which the input method made into other text ("hello world" came out as Hangul letters). It now goes in as written on GNOME (Ubuntu 22.04 to 26.04, Debian 12 and 13, Fedora), on X11 desktops with IBus and on Macs, and the input method stays in its mode; Windows already took it so. A computer with an older version still gets keys.
- **GNOME, right after ibus-daemon starts over (it can abort on its own):** text no key makes (Korean, accented letters, emoji) typed into a terminal went nowhere until someone clicked there; it now goes in at once.
- **A GNOME computer that changed between a Wayland and an Xorg session:** such text could be handed to the input method of the session before, and be lost; it now goes to the one that runs.
- **kitty, Alacritty, WezTerm or st on X11 on a GNOME computer with a camera:** text pasted there was pasted with Ctrl+V, which those terminals ignore; it now goes with Ctrl+Shift+V, as on one without a camera.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
