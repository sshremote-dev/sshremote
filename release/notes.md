Remote access by ID on Linux stays reachable when its program is replaced.

- **A newer .deb or .rpm, or `sshremote update`, on a Linux computer with remote access set up:** it could not be reached by its ID afterwards, until the next sign-in or restart. It is reached at once now, and its service goes on as the new version by itself as soon as nobody is connected; what was left running there (a tmux in a terminal) keeps running.
- **Coming from 0.33.8 or before:** the package ends the older service for it to start again as the new version, once nobody is connected and nothing is left running in it.
- **The icon in the top bar, and windows open through an update on Linux,** start what they are asked to again: a click on the icon opened nothing.

0.33.8 brought Korean and other text no key makes, typed into terminals too on GNOME (Ubuntu 22.04 to 26.04): its [notes](https://github.com/sshremote-dev/sshremote/releases/tag/v0.33.8).

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
