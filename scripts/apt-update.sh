#!/bin/sh
# apt-update.sh: apt-get update, tried again for a few minutes while a mirror is caught half
# synced ("File has unexpected size ... Mirror sync in progress?"), which failed whole releases.
for i in 1 2 3 4 5 6; do
    apt-get update && exit 0
    echo "apt-get update failed (try $i); again in a minute" >&2
    sleep 60
done
exit 1
