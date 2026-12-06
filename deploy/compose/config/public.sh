#!/bin/sh
set -eu
case "$PUBLIC_HOST" in
    ''|*[!a-zA-Z0-9.-]*) echo 'Use a DNS hostname without a scheme, port or slash.' >&2; exit 2 ;;
esac
umask 077
sed "s/learn\.example\.com/$PUBLIC_HOST/g" /etc/memoswish/public.toml >/tmp/public.toml
exec memoswishd --config /tmp/public.toml "$@"
