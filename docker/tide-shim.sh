#!/bin/sh
set -eu

if [ "$(id -u)" != "0" ]; then
    exec /usr/local/libexec/tide "$@"
fi

uid="${PUID:-1000}"
gid="${PGID:-1000}"
data="${TIDE_DATA_DIR:-/data}"

getent group "$gid" >/dev/null || groupadd -g "$gid" tideci
getent passwd "$uid" >/dev/null || useradd -u "$uid" -g "$gid" -M -s /bin/sh tideci

writable() {
    setpriv --reuid="$uid" --regid="$gid" --clear-groups -- test -w "$1"
}

# Only fix ownership when the app user cannot write, so docker exec does not
# re-walk the whole data folder on filesystems that report fixed owners.
if [ -d "$data" ]; then
    for path in "$data" "$data/jobs" "$data/ssh" "$data/tideci.db"; do
        if [ -e "$path" ] && ! writable "$path"; then
            chown -R "$uid:$gid" "$data"
            break
        fi
    done
fi

exec setpriv --reuid="$uid" --regid="$gid" --clear-groups -- /usr/local/libexec/tide "$@"
