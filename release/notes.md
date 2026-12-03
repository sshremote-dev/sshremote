Small fixes to typing as written, after 0.33.18.

- **Escape, Backspace and line breaks in text an AI types** are pressed as keys also on a computer that still runs 0.33.16, and the answer counts what was typed.
- **Right after ibus-daemon starts over slowly (GNOME, X11 with IBus):** typing through it is no longer given up for the rest of the connection.
- **A control set to empty text (MCP `type_into` with nothing)** is cleared where the program gives no other way than typing.
- **A click after typed text** no longer holds the next text back.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
