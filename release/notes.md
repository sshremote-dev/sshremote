Text typed into GNOME keeps its order behind a slow IBus, and a team's audit events are never lost.

- **Typing into GNOME and X11 through IBus**: the program now waits up to five seconds for IBus to say a text arrived before it types what follows, so keys and texts typed after it no longer overtake it when IBus is slow. After one answer that late, and while a key is held down there, it waits one second as before, so input is not held up for long.
- **Team audit events** are never lost on their way to the team server: events that could not be put back are kept and sent later, a line torn by a crash spoils only itself, an event added while others were being sent is sent too, and events the server already has are not sent twice.
- **A request to the team server** gives curl its body through a pipe, not a file in the settings folder: where remote access runs as root at the login screen, nobody can swap that file for one only root may read. A curl that fails early is no longer left behind.
- **The list of unfinished transfers and the chat history** are read and written as themselves, never through a link put in their place, and are kept readable by their user alone.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
