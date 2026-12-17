This release improves remote input on Windows and reduces delays during screen updates.

- Windows now sends physical keys by scan code and preserves the order of relative mouse movements.
- Hover over the connection status to see the Windows input agent's build, privileges and service state. Update both ends to see these details.
- In VMware Workstation, use **Grab VMware input** in the keyboard menu while the virtual machine is in front to capture input before clicking.
- A separate worker serializes, compresses and sends screen updates. After keyboard, button or wheel input, large changes can be sent without waiting for a second paint.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
