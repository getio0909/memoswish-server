#!/bin/sh
set -eu
[ "$#" -eq 0 ] || { echo 'Usage: init.sh' >&2; exit 2; }
cd "$(dirname "$0")"
umask 077
test ! -e .env || { echo 'Installation already initialized.' >&2; exit 1; }
stage=$(mktemp -d .env.init.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
# 最后发布 .env，硬链接保证并发初始化不会覆盖已有文件。
openssl rand -hex 32 >"$stage/password"
chmod 400 "$stage/password"
cp .env.example "$stage/env"
ln -T "$stage/password" .env.postgres-password
ln -T "$stage/env" .env
echo 'Created .env and .env.postgres-password. Keep them with your private backups.'
