A fix for programs opened in a pane on X11 desktops (Xfce, MATE, LXQt, KDE Plasma on X11 and others).

- **The first program opened in a pane after the app starts for the first time** could be missed: the desktop's panel made a window as the app's tray icon appeared, and the pane held that window instead. A window of the desktop's panels is no longer taken for the program's.
- **A program that shows its tray icon before its main window** (some chat and music players): the pane held the tray icon. A window the system tray takes is no longer taken for the program's.
- A panel's window or a tray icon made while a pane waits for its program is no longer kept see-through meanwhile.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
