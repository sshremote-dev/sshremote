#!/bin/sh
# SSH Remote for Linux and macOS, for this user:
#   curl -fsSL https://sshremote.dev/install.sh | sh
# Takes the current version for this system and processor, and its SHA-256, from
# https://sshremote.dev/download/latest.json, downloads it from GitHub Releases and checks it.
# Linux: ~/.local/bin/sshremote, where
# the viewer also looks for it on a host over SSH. macOS: SSH Remote.app in /Applications (in
# ~/Applications where /Applications cannot be written). $SSHREMOTE_INSTALL_DIR puts it there
# instead. On Linux it is started once: where libraries are missing, they are named with the command
# that installs them, and what cannot start replaces nothing that does.
# To remove it: `sshremote remote-access uninstall` if the service was installed, then delete the
# program, and ~/.config/sshremote for its settings.
set -eu

fail() {
  echo "sshremote install: $*" >&2
  exit 1
}

# The libraries this system lacks for the program $1, one a line, and of those named in $2, which
# the window opens by itself. The loader tells, without starting anything.
lacking() {
  LC_ALL=C LD_TRACE_LOADED_OBJECTS=1 LD_PRELOAD="$2" "$1" 2>&1 < /dev/null |
    sed -n "s/^[[:space:]]*\([^ ]*\) => not found.*/\1/p; s/.*object '\([^']*\)' from LD_PRELOAD cannot be preloaded.*/\1/p" |
    LC_ALL=C sort -u
}

# Debian and Ubuntu renamed libasound2 with glibc 2.39.
since_t64() {
  has=$(getconf GNU_LIBC_VERSION 2> /dev/null | cut -d ' ' -f 2)
  [ "$(printf '2.39\n%s\n' "$has" | sort -V | head -n 1)" = 2.39 ]
}

# The package that has the library $1, for the package manager $2 (nothing: not known).
package() {
  case "$2:$1" in
    # By what they provide: the names differ between these systems.
    dnf:* | zypper:*) echo "'$1()(64bit)'" ;;
    apt:libgst* | apt:libgobject-* | apt:libglib-*) echo libgstreamer-plugins-base1.0-0 ;;
    apt:libasound.so.2) if since_t64; then echo libasound2t64; else echo libasound2; fi ;;
    apt:libstdc++.so.6) echo libstdc++6 ;;
    apt:libgcc_s.so.1) echo libgcc-s1 ;;
    apt:libX11.so.6) echo libx11-6 ;;
    apt:libX11-xcb.so.1) echo libx11-xcb1 ;;
    apt:libXcursor.so.1) echo libxcursor1 ;;
    apt:libXi.so.6) echo libxi6 ;;
    apt:libxkbcommon.so.0) echo libxkbcommon0 ;;
    apt:libxkbcommon-x11.so.0) echo libxkbcommon-x11-0 ;;
    apt:libEGL.so.1) echo libegl1 ;;
    apt:libwayland-client.so.0) echo libwayland-client0 ;;
    apt:libwayland-egl.so.1) echo libwayland-egl1 ;;
    pacman:libgst* | pacman:libgobject-* | pacman:libglib-*) echo gst-plugins-base-libs ;;
    pacman:libasound.so.2) echo alsa-lib ;;
    pacman:libstdc++.so.6 | pacman:libgcc_s.so.1) echo gcc-libs ;;
    pacman:libX11*) echo libx11 ;;
    pacman:libXcursor.so.1) echo libxcursor ;;
    pacman:libXi.so.6) echo libxi ;;
    pacman:libxkbcommon.so.0) echo libxkbcommon ;;
    pacman:libxkbcommon-x11.so.0) echo libxkbcommon-x11 ;;
    pacman:libEGL.so.1) echo libglvnd ;;
    pacman:libwayland-*) echo wayland ;;
  esac
}

# Says, after the words $2, how to install the libraries $1, one a line.
how_to_install() {
  with=
  for m in apt dnf zypper pacman; do
    if command -v "$m" > /dev/null; then
      with=$m
      break
    fi
  done
  packages=$(printf '%s\n' "$1" | while read -r lib; do package "$lib" "$with"; done | LC_ALL=C sort -u | tr '\n' ' ')
  packages=${packages% }
  echo "$2"
  if [ -z "$packages" ]; then
    echo "  (the packages of this system that have them)"
    return
  fi
  as=
  [ "$(id -u)" = 0 ] || as='sudo '
  case "$with" in
    apt) echo "  ${as}apt update && ${as}apt install -y $packages" ;;
    pacman) echo "  ${as}pacman -S --needed $packages" ;;
    *) echo "  ${as}$with install -y $packages" ;;
  esac
}

# A remote access service from before 0.33.9 can start nothing once its program $1 is replaced, so
# nobody could connect: it is started again, if nothing else runs in it (nobody is connected).
renew() {
  pid=$(systemctl --user show -p MainPID --value sshremote-access 2> /dev/null) || return 0
  [ "$(readlink "/proc/$pid/exe" 2> /dev/null)" = "$1 (deleted)" ] || return 0
  group=$(sed -n 's/^0:://p' "/proc/$pid/cgroup")
  if [ "$(cat "/sys/fs/cgroup$group/cgroup.procs" 2> /dev/null)" = "$pid" ]; then
    systemctl --user restart sshremote-access || :
  else
    echo "Remote access runs the version before still, and someone is connected or left something running there. From 0.33.9 on it changes over by itself; before, with: systemctl --user restart sshremote-access"
  fi
}

main() {
  case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    *) fail "no build for $(uname -s); on Windows, in PowerShell: irm https://sshremote.dev/install.ps1 | iex" ;;
  esac
  case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) arch=$(uname -m) ;;
  esac
  index=$(curl -fsSL https://sshremote.dev/download/latest.json) || fail "could not read https://sshremote.dev/download/latest.json"
  # Each file's entry on a line of its own, however the list is laid out.
  entries=$(printf '%s' "$index" | tr -d ' \n\r\t' | sed 's/},{/}\n{/g; s/"files":\[/\n/')
  version=$(printf '%s\n' "$index" | tr -d ' \n\r\t' | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')
  entry=$(printf '%s\n' "$entries" | grep "\"os\":\"$os\"" | grep -E "\"arch\":\"($arch|universal)\"" | head -n 1)
  [ -n "$entry" ] || fail "no build for $os on $arch; build it from source: https://github.com/sshremote-dev/sshremote"
  if [ "$os" = linux ]; then
    case "$arch" in aarch64) loader=/lib/ld-linux-aarch64.so.1 ;; *) loader=/lib64/ld-linux-x86-64.so.2 ;; esac
    [ -e "$loader" ] || fail "SSH Remote is built for systems with glibc: $loader is missing here"
  fi
  field() { printf '%s\n' "$entry" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }
  name=$(field name)
  sum=$(field sha256)
  url=$(field url)
  [ -n "$version" ] && [ -n "$sum" ] && [ -n "$name" ] || fail "sshremote.dev lists $name without its version or SHA-256"
  case "$url" in https://*) ;; *) fail "$name is listed at $url, which is not https" ;; esac
  tmp=$(mktemp -d)
  new=
  trap 'rm -rf "$tmp"; rm -f "$new"' EXIT
  echo "Downloading SSH Remote $version ($arch) from GitHub Releases..."
  curl -fL --progress-bar -o "$tmp/$name" "$url" || fail "the download failed"
  if command -v sha256sum > /dev/null; then
    got=$(sha256sum "$tmp/$name" | cut -d ' ' -f 1)
  else
    got=$(shasum -a 256 "$tmp/$name" | cut -d ' ' -f 1)
  fi
  [ "$got" = "$sum" ] || fail "the download's SHA-256 ($got) is not the one sshremote.dev lists; nothing was changed"
  if [ "$os" = macos ]; then
    apps=${SSHREMOTE_INSTALL_DIR:-/Applications}
    if [ ! -w "$apps" ]; then
      apps="$HOME/Applications"
      mkdir -p "$apps"
    fi
    ditto -x -k "$tmp/$name" "$tmp/app"
    rm -rf "$apps/SSH Remote.app"
    mv "$tmp/app/SSH Remote.app" "$apps/"
    echo "SSH Remote $version is in $apps/SSH Remote.app"
    echo "Its program, for SSH and the command line: $apps/SSH Remote.app/Contents/MacOS/sshremote"
  else
    bin=${SSHREMOTE_INSTALL_DIR:-$HOME/.local/bin}
    mkdir -p "$bin"
    # Beside it first, then renamed over it: a copy that runs keeps running.
    new="$bin/.sshremote.new"
    cp "$tmp/$name" "$new"
    chmod 755 "$new"
    window=
    if [ -n "${WAYLAND_DISPLAY:-}" ]; then
      window="libwayland-client.so.0 libwayland-egl.so.1 libxkbcommon.so.0 libEGL.so.1"
    elif [ -n "${DISPLAY:-}" ]; then
      window="libX11.so.6 libX11-xcb.so.1 libXcursor.so.1 libXi.so.6 libxkbcommon.so.0 libxkbcommon-x11.so.0 libEGL.so.1"
    fi
    if said=$("$new" --version 2>&1 < /dev/null); then
      starts=yes
    else
      starts=no
      glibc=$(LC_ALL=C LD_TRACE_LOADED_OBJECTS=1 "$new" 2>&1 < /dev/null | sed -n 's/.*: version .GLIBC_\([0-9.]*\). not found.*/\1/p' | sort -V | tail -n 1)
      [ -z "$glibc" ] || fail "SSH Remote $version needs glibc $glibc or later, and this system has $(getconf GNU_LIBC_VERSION | cut -d ' ' -f 2); nothing was changed"
      [ -n "$(lacking "$new" "")" ] || fail "SSH Remote $version does not start here; nothing was changed. It says: $said"
    fi
    lacks=$(lacking "$new" "$window")
    list=$(printf '%s\n' "$lacks" | tr '\n' ' ')
    list=${list% }
    if [ "$starts" = no ] && "$bin/sshremote" --version > /dev/null 2>&1 < /dev/null; then
      echo "SSH Remote $version does not start here yet; the copy in $bin/sshremote stays as it was." >&2
      echo "This system lacks these libraries: $list" >&2
      how_to_install "$lacks" "Install them, then run this installer again:" >&2
      exit 1
    fi
    mv -f "$new" "$bin/sshremote"
    echo "SSH Remote $version is in $bin/sshremote"
    renew "$(readlink -f "$bin")/sshremote"
    case ":$PATH:" in
      *":$bin:"*) ;;
      *) echo "Add $bin to PATH to run it as sshremote" ;;
    esac
    if [ "$starts" = no ]; then
      echo "It does not start yet: this system lacks these libraries: $list" >&2
      how_to_install "$lacks" "Once they are installed, it is ready:" >&2
      exit 1
    elif [ -n "$lacks" ]; then
      echo "Its window does not open here yet: this system lacks these libraries: $list"
      how_to_install "$lacks" "Once they are installed, it opens:"
    fi
  fi
}

main "$@"
