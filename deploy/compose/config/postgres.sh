#!/bin/sh
set -eu
# 文件型 secret 保留宿主权限。给 daemon 的 UID 单独生成只读口令文件。
umask 077
IFS= read -r password <"$POSTGRES_PASSWORD_FILE"
case "$password" in
    ''|*[!0-9a-fA-F]*) echo 'Expected a hex PostgreSQL password.' >&2; exit 1 ;;
esac
tmp=$(mktemp /run/memoswish-db/.pgpass.XXXXXXXX)
trap 'rm -f "$tmp"' EXIT
printf 'postgres:5432:memoswish:memoswish:%s\n' "$password" >"$tmp"
chmod 400 "$tmp"
chown 10001 "$tmp"
mv -f "$tmp" /run/memoswish-db/pgpass
exec docker-entrypoint.sh "$@"
