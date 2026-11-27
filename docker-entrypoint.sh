#!/bin/sh
set -eu

app=/usr/local/libexec/bui-media-cave
gid=${PGID:-10001}
case "$gid" in
    0*|*[!0-9]*) echo 'PGID must be a positive decimal group ID.' >&2; exit 1 ;;
esac
if ! [ "$gid" -le 4294967294 ] 2>/dev/null; then
    echo 'PGID exceeds the Linux group ID range.' >&2
    exit 1
fi

if [ "$(id -u)" != 0 ]; then
    if [ -n "${PGID:-}" ]; then
        case " $(id -G) " in
            *" $gid "*) ;;
            *) echo 'The Docker user override must include the configured PGID.' >&2; exit 1 ;;
        esac
    fi
    exec "$app" "$@"
fi

# Keep the state volume group and any extra groups supplied by Docker.
groups=10001
for extra in $(id -G); do
    case "$extra" in
        0|10001) ;;
        *) groups="$groups,$extra" ;;
    esac
done
exec /usr/bin/setpriv --reuid 10001 --regid "$gid" --groups "$groups" \
    --no-new-privs "$app" "$@"
