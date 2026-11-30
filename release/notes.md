A release that puts the inside of the program in order; it does what 0.33.4 did.

- Remote access by ID is in smaller parts (its settings, who is in, the guard against guessing, who may come in, the service, the command line), and reaching a relay has a place of its own.
- The agent's picture loop, the web gateway's page and the viewer's window keep their state in named parts, and the viewer's toolbar is built from smaller pieces.
- Why a computer turned a viewer away is read in one place for the window, the sign-in dialog and the web gateway, and the web page hears from the gateway itself when the authenticator app's code is wanted.
- The password given with its two-step code or a trusted device's token has one reader and writer; Windows security descriptors free themselves; mouse buttons and modifier keys map to Linux input codes in one place; and input to a shared window keeps to it by one rule on GNOME, Windows and macOS.
- A test of computers that let in only some IDs no longer depends on which test ran before it.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
