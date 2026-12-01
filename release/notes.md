The .deb on Ubuntu 22.04 and Debian 12, and Shift and Ctrl kept with their keys and clicks on GNOME.

- **Ubuntu 22.04 and Debian 12:** the .deb installs there (it asked for glibc 2.39, now 2.35). The Linux programs are built in Ubuntu 22.04, so nothing about glibc is printed as they start there.
- **GNOME before 45** (Ubuntu 22.04, Debian 12): what is typed with Shift, and shortcuts with Ctrl, arrive as typed. GNOME let a change of Shift overtake the letters before it, so "%" arrived as "5" and Ctrl+D as "d".
- **GNOME of every version:** a click or a turn of the wheel right after pressing Ctrl or Shift keeps it.
- **The one-line installer on Linux** names the libraries a system lacks with the command that installs them, and says so where the program cannot run (glibc before 2.35, or none); before, it only said where it had put the program.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
