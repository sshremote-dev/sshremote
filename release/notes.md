The window without administrator rights on Windows, no console windows flashing up, and the app's toolbar in the browser.

- **Windows, opened from the notification area:** a window without administrator rights shows this computer's ID, how remote access is doing, who is connected (and ends their connection) and who came lately, and turns remote access on and off (Windows asks then). Only the password and the settings open the window again as administrator; before, it showed nothing but that question each time.
- A double click on the icon opens one window, not two, and a click brings up a window opened as administrator that was minimized.
- **No console windows flash up** as the service is installed, removed, started or stopped, or as the MSI installs, upgrades, repairs or removes.
- Stopping the service no longer says it failed (error 109) when it stopped.
- **In the browser,** the toolbar is the app's: the same icons in the same order against the right edge, the view in one menu, and the round trip in a place of fixed width, so no button moves as the figures change. The rest of the figures show over the name. What does not fit goes into one menu (before, buttons were cut off at the right in narrower windows).
- In the browser's full screen a small tab at the top edge tells the connection and drops the toolbar over the picture; it can be pinned, dragged along the edge, and worked with Ctrl+Alt+Home.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
