#!/bin/sh
set -eu
path=${PUBLIC_PATH:-}
# 在 Caddy 展开变量前拒绝通配符、点路径和空段。
case "$path" in
    ''|/) path='' ;;
    *[!A-Za-z0-9._~/-]*|*//*|*/./*|*/../*|*/.|*/..) echo 'Invalid public base path.' >&2; exit 2 ;;
    /*) path=${path%/} ;;
    *) echo 'Public base path must start with a slash.' >&2; exit 2 ;;
esac
export PUBLIC_PATH="$path"
exec "$@"
