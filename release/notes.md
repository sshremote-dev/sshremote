A fix for programs opened in a pane of the app.

- **A program opened in a pane** while someone connects to this computer: the notice that someone connected could be taken for the program's window and held in the pane in its place (Windows, X11 desktops, KDE Plasma, GNOME). The notice is now always left where it is, and the program's window goes into the pane. A window the pane will not take (the notice, a dialog of another program) is no longer kept see-through while the pane waits.
- **GNOME:** the sshremote helper extension is brought up to date by the app as well as by the agent, never over a newer one; GNOME loads it at the next login. Until then the app lets go of a notice an older helper catches.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
