Text typed into GNOME leaves the computer's input method as it was, in any language.

- **Korean, Chinese, Japanese and every other input method on a GNOME computer (Ubuntu 22.04 to 26.04, Debian 12 and 13):** text no key there makes (Korean, accented letters, emoji) goes in as GNOME's own emoji picker puts it in, and the input method in use stays as it was, in its own mode: Hangul in Hangul, Pinyin in Chinese, Mozc and Anthy in Hiragana. Before, such text left the Hangul input method in Latin mode, and where a Chinese or Japanese one (or Hangul set to start in Hangul) was in use, it was pasted, which terminals do not take. It also takes a few milliseconds instead of twenty.
- **GNOME on Xorg:** such text reaches terminals there too; before, it was pasted with Ctrl+V, which they do not take.
- **kitty run on X11, and other terminals there that take no input method:** such text is pasted with Ctrl+Shift+V, which they take.
- **Text typed right after keys, or two texts one after the other:** each arrives in its place, also while GNOME Shell is busy; two within a moment could lose the first.
- **One window or program shared alone on GNOME:** keys and text right after a click into it reach it; until GNOME had been asked again, they were turned away as if it did not have the focus.
- **GNOME 42 to 44 (Ubuntu 22.04, Debian 12):** the helper extension the viewer offers to install loads there too, so a window or program can be picked from a list and shared alone, and a program opened in a pane of the app is held in it. Before, it was installed but never loaded.
- **The .rpm** installs where glibc is 2.35 or newer, as the program needs no more; it asked for 2.39.

Install with one line (`irm https://sshremote.dev/install.ps1 | iex` in PowerShell, `curl -fsSL https://sshremote.dev/install.sh | sh` on macOS and Linux), or download the file for your system below. An installed copy updates itself with `sshremote update`. `SHA256SUMS` lists every file's SHA-256, as does the signed [list](https://sshremote.dev/download/latest.json) the program updates from.
