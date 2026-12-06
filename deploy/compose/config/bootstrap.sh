#!/bin/sh
set -eu
email=${1:?Usage: bootstrap EMAIL}
printf 'Owner password (input hidden): ' >&2
if [ -t 0 ]; then
    terminal=$(stty -g)
    trap 'stty "$terminal"' EXIT
    trap 'exit 1' HUP INT TERM
    stty -echo
fi
IFS= read -r password
if [ -t 0 ]; then stty "$terminal"; fi
printf '\n' >&2
# 一行内的可打印口令允许引号及反斜杠。拒绝不能直接放入 JSON 字符串的控制字符。
if printf '%s' "$email$password" | LC_ALL=C grep -q '[[:cntrl:]]'; then
    echo 'Email and password must be single-line text without control characters.' >&2
    exit 2
fi
quote() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'; }
email=$(quote "$email")
password=$(quote "$password")
MEMOSWISH_REGISTRATION_OPEN=true memoswishd --bind 127.0.0.1:8787 serve &
pid=$!
trap 'kill -TERM "$pid" 2>/dev/null || :; wait "$pid" || :' EXIT
trap 'exit 1' HUP INT TERM
if ! curl --noproxy '*' --retry 30 --retry-connrefused --retry-delay 1 -fs -o /dev/null http://127.0.0.1:8788/readyz; then
    echo "Bootstrap daemon did not become ready." >&2
    exit 1
fi
post() {
    curl --noproxy '*' -fsS -o /dev/null -H 'Content-Type: application/json' --data-binary @- "http://127.0.0.1:8787/v1/auth/$1"
}
printf '{"email":"%s","password":"%s","display_name":"Owner"}' "$email" "$password" | post sessions/register
printf '{"email":"%s","password":"%s"}' "$email" "$password" | post sessions
echo 'Workspace owner created and password login verified.'
