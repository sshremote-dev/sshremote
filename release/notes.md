Faster uploads on a straight path, and what a review of 0.33.26 found.

- **Uploads on a straight path** (files to the computer, a tunnel's upload) over a long connection are several times faster: what is sent is now spread over the round trip. Sent all at once, some of it was lost at the other computer and the speed collapsed (measured at 200 ms round trip: 2 to 4 MB/s before, 10 to 11 MB/s now).
- **`sshremote tunnel 123456789 ...`** finds the computer's saved password and goes through the relay set here; stopped, it closes its ssh forwards on macOS too; it says what ssh said when a forward cannot open.
- **Tunnels with a 0.33.25 computer or viewer**: a connection that ended well is no longer closed with a reset, which could cut its last data.
- More than sixteen connections that back up at once through a tunnel no longer lose one.
- French, Estonian and Urdu: the message that the other computer's SSH Remote is older no longer reads as if it were this computer's.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
