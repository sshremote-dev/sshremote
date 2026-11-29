A release that closes what the last review left open.

- Connections: between two computers on this version each frame's length, and its mark as the two sides' own words, is sealed with it, so nothing on the way can turn one kind into the other (older versions connect as before); packet numbers on a straight path no longer run out after 2^32 packets.
- Screens: sessions on one desktop set a screen's resolution back in turn (the last to end puts back the screen's own, a session that ended without a word is set back by the next); on Windows a screen one session added waits for those another session added after it, rather than taking theirs away.
- Windows: the service holds the printer's pipe from the start, so no other program can take its jobs, and each job goes to the folder of the person who printed it, written as them (one of someone not signed in goes nowhere); programs started as the person signed in get their own pipes and nothing else of the service's; what failed uploads leave is deleted as the person signed in; a window a pane gave up on is never left invisible.
- Viewer: an agent's messages wait while the window takes none (minimized), instead of filling memory.
- Web gateway: reached at 127.0.0.1 it answers only to this computer's own names, so another site whose name was turned to point there (DNS rebinding) gets nothing; behind a proxy on the same computer the proxy passes X-Real-IP or X-Forwarded-For, as before.
- Teams: the app's month-long sign-in no longer reaches the administration; administrators sign in to the console for it.
- Linux login screen with several monitors: the pointer lands where pointed on each, whatever their scale and place; desktops whose own virtual pointer goes with the portal keep it to the shared monitor.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
