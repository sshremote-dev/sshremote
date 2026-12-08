The Markdown view reads links and code spans better, and the list of computers works with a finger.

- **The terminal's Markdown view**: a link whose label has brackets (`[[1]](…)`), an address with brackets of its own, and one written between angle brackets are links as written; a label is no longer taken from an earlier bracket (`see [1] and [docs](…)`). A code span opened with two or more backticks ends at as many. A star between two numbers (`2*3`) is a star.
- **The list of computers** shows each row's menu button always, not only under the mouse (a finger or a pen never hovers), and a row reached with the keyboard shows that it has the focus.
- **A notice** is copied with a right click, and a right click on one no longer opens the Markdown view's menu under it.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
