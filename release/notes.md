Screen readers can use the program, and code in the terminal's Markdown view is coloured by its language.

- **Screen readers** (NVDA, Narrator, VoiceOver, Orca) now read every icon button by what it does, not as a symbol: the toolbars, the tab strip, the find bar, the Markdown view's copy and save buttons and the rest. The computers in the list are read as list items with their names, and the one picked is said to be picked; tabs are read by their names, without the round trip that changes while they are shown. The record button says "Stop recording" while it records, without its clock.
- **The terminal's Markdown view** names the language of code it finds by its colours (Rust, Python, JavaScript, Go, C, C++, shell, JSON) when the code plainly is that language, so it is coloured as such and saved with that file name ending; code that could be one of several is left plain.
- **Code blocks** are coloured once and kept, not coloured again on every frame.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
