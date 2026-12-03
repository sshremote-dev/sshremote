Fixes to typing as written, from two reviews of 0.33.16.

- **GNOME and X11 with IBus, when ibus-daemon starts over while text is being typed:** text no key makes (Korean, accented letters, emoji) went nowhere in a terminal for the next half minute; it goes in at once now.
- **Macs with a Korean, Japanese, Chinese or other input method on:** text an AI typed with an emoji at its sixteenth place was lost whole; every character arrives now.
- **Text an AI puts into a control (MCP `type_into`) where the program gives no other way than typing:** it goes in as written too, whatever input method is on.
- **Control characters in text an AI types** press their keys, in their place among the text: Escape, Backspace (also for DEL), and Ctrl with a letter for the others (`\x03` is Ctrl+C).
- **X11 desktops:** a click right after typed text waits until the text has arrived.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
