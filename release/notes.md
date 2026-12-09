Remote access settings changed in two places at once no longer undo each other.

- **Remote access settings** are saved by what each window, command or menu changed, onto the settings as they are kept at that moment, under a lock every process takes (a file beside the settings; on Windows a mutex only administrators and the service can hold). Before, a window or a `sshremote remote-access ...` command wrote back its whole copy, so a change made meanwhile by another window, the command line or remote access itself (a device trusted, a one-time password used, a key pinned) could be lost.
- **Trusted devices and the devices of listed IDs** are kept entry by entry: forgetting one forgets that one alone, a device added meanwhile stays, and "Forget them" forgets all of them, those trusted meanwhile too. Taking an ID off the list forgets its device, whoever changes the list.
- **A relay made the main one** is no longer also kept as one of the other relays.
- **The window** no longer shows settings read just before it saved them, from the window or the menu in the notification area.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
