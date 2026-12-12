A fix for programs opened in a pane, or by another computer, under tiling window managers on X11 (i3, bspwm, awesome, xmonad and others).

- **A program opened in a pane under a tiling window manager** never showed there: these window managers place every window themselves, so the pane cannot hold the program's window over it. The pane now shows the program as it shows one of another computer, kept to the program's own windows.
- **A program started from another computer on i3** was found late or not at all: i3 leaves new windows out of the list of windows in their stacking order until they move. New windows are now found at once.
- A notification that appears just as a program starts is no longer taken for the program's window, and notifications are no longer listed among the windows that can be shared on their own (X11).

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
