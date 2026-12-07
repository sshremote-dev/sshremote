What reviews of 0.33.31 to 0.33.33 found, mostly in tunnels (0.33.34 and 0.33.35 were not published).

- **A tunnel to a computer older than 0.33.30 reached on this network** (not through the relay) came up no more in 0.33.33: it said at the door that it only forwards, the older computer hung up, and the tunnel never came again plainly. It does now, also when the relay does not reach that computer; an answer from the computer itself through the relay, such as a wrong password, is still shown as it is.
- **A computer older than 0.33.30 reached through the relay** while another on this network turned the password down was taken for a wrong password, and its tunnels ended for good; they come again plainly now.
- A computer reached through the relay that asks for the code of its authenticator app (or no longer trusts this device) was shown as turning down a wrong password when another address on this network had done so; what it asks is shown now, and the code can be given.
- A computer that only another of its relays sees is reached through that one also where an address on this network turned the password down, where that address's word stood.
- **Tunnels that open ports there**, several closed and opened again at once, each get their port back at once.
- **Past sixty-four tunnels to one computer**, the next ones were passed over there: one that opens a port there waited unanswered (and could take a later answer for its own), and the person at that computer was not shown the others, not even a proxy to the whole network. Each is now answered and shown.
- **A program reached through a tunnel** that was still sending when the program on this side went away is broken off at once, where it could be left waiting for minutes; so is one on this side when the far one goes away.
- A connection that only forwards and finds the computer slow to answer is told it timed out, where it tried again at once.
- One address of this network that drops a connection at its start no longer keeps the next address or the relay from taking it, and is not taken for one answering in another computer's place.
- Asking to be let in without a password over a slow link is told it timed out, where it was taken for a computer that takes no requests.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
