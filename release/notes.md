Tunnels through a computer reached by its ID, and Remote Desktop.

- **There to here, and SOCKS, by ID**: a tunnel through a computer reached by its ID can now also be a port there that leads to this computer, or a SOCKS proxy here (versions 4, 4a and 5) that goes out from there; before, only a port here led there. A port there needs this version on that computer too.
- **Told as it is from the start**: the person at that computer is told what a connection that only forwards does as soon as it comes (a port and which, or the network through their computer); before, they were told the screen was seen until the first connection went through the tunnel.
- **Ended there stays ended**: a tunnel by ID that the person at the computer ended (also from its list of viewers) or did not let in, that sat idle longer than the computer allows, or whose saved password is not the computer's, is not opened again by itself; before, it was back a second later. One whose port right is taken away is told so and closes.
- **The screen is let go of** by a connection that only forwards, so GNOME no longer marks the screen as shared for it.
- **Tunnels by ID carry more**: a program that says it sends no more and then reads the answer gets it; `localhost` is tried at each of its addresses; a connection through a tunnel no longer waits up to a tenth of a second to be taken; after a reconnect, an old connection's end no longer closes a new one.
- **Remote Desktop on a Mac** opens in Windows App: macOS took the link it was given for no URL, so nothing opened.
- The message that Remote Desktop opened no longer stands under the title "On this network".

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
