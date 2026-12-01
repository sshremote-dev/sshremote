# Part of the .deb's and .rpm's scripts. A remote access service from before 0.33.9 can start
# nothing once its program is replaced, so nobody could connect: each is ended, for systemd to
# start it again, as soon as nothing else runs in it (nobody is connected). Later ones see to it.
if [ -d /run/systemd/system ] && command -v systemd-run > /dev/null; then
  systemd-run --quiet --collect --unit="sshremote-renew-$$" --description="SSH Remote: the older remote access services end" sh -c '
    while :; do
      left=
      for g in $(find /sys/fs/cgroup -type d -name sshremote-access.service); do
        all=$(cat "$g/cgroup.procs")
        for p in $all; do
          [ "$(readlink "/proc/$p/exe")" = "/usr/bin/sshremote (deleted)" ] || continue
          if [ "$all" = "$p" ]; then kill "$p"; else left=1; fi
        done
      done
      [ "$left" ] || exit 0
      sleep 20
    done' || :
fi
