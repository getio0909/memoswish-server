#!/bin/sh
set -eu
case "$PUBLIC_HOST" in
    ''|*[!a-zA-Z0-9.-]*) echo 'Use a DNS hostname without a scheme, port or slash.' >&2; exit 2 ;;
esac
umask 077
config_dir=$(dirname "$0")
rendered_config="${TMPDIR:-/tmp}/public.toml"
sed "s/learn\.example\.com/$PUBLIC_HOST/g" "$config_dir/public.toml" >"$rendered_config"
# 根部署沿用渲染后的配置及运营者已有的环境变量覆盖。
if [ -n "${PUBLIC_PATH:-}" ]; then
    export MEMOSWISH_OAUTH_ISSUER="https://$PUBLIC_HOST$PUBLIC_PATH"
    export MEMOSWISH_OAUTH_PUBLIC_BASE_URL="$MEMOSWISH_OAUTH_ISSUER"
    export MEMOSWISH_OAUTH_MCP_RESOURCE="$MEMOSWISH_OAUTH_ISSUER/mcp"
fi
exec memoswishd --config "$rendered_config" "$@"
