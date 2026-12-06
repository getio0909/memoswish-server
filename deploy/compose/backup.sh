#!/bin/sh
set -eu
umask 077
action=${1:-}
cd "$(dirname "$0")"
if [ "$action" = project-name ]; then
    # 安装目录使用模板的单行字面量，终端显式选择优先。
    project=${COMPOSE_PROJECT_NAME-$(sed -n 's/^COMPOSE_PROJECT_NAME=//p' .env)}
else
    project=${2:-}
fi
dest=${3:-}
case "$project" in ''|[-_]*|*[!a-z0-9_-]*) echo 'Supply the exact Compose project name.' >&2; exit 2;; esac
if [ "$action" = project-name ]; then
    printf '%s\n' "$project"
    exit 0
fi
case "$dest" in /*) ;; *) echo 'Supply an absolute backup directory outside this installation.' >&2; exit 2;; esac
engine=${ENGINE:-docker}
# 独立的只读归档工具版本，保证旧备份仍由相同的 GNU tar 解包。
helper=ghcr.io/getio0909/memoswish-server:1.0.0-rc.1
volumes='data pgdata caddy_data caddy_config'
case "$action" in
backup)
    case "$(realpath -m "$dest")/" in "$(pwd -P)/"*) echo 'Choose a backup directory outside the installation.' >&2; exit 2;; esac
    test -f .env
    # 先验证主卷存在。调用者保持全部写入者停止，直至归档校验完成。
    "$engine" volume inspect "${project}_data" >/dev/null
    present=$("$engine" volume ls --format '{{.Name}}')
    selected=''
    for v in $volumes pgpass; do
        if printf '%s\n' "$present" | grep -Fxq "${project}_$v"; then
            attached=$("$engine" ps -aq --filter "volume=${project}_$v")
            if [ -n "$attached" ]; then echo 'Run compose down before backup.' >&2; exit 1; fi
            [ "$v" = pgpass ] || selected="$selected $v"
        fi
    done
    mkdir -m 700 -- "$dest"
    for v in $selected; do
        "$engine" run --rm --no-healthcheck --network none --user 0 --entrypoint tar \
            --mount "type=volume,src=${project}_$v,dst=/volume,readonly" \
            "$helper" --numeric-owner -C /volume -czf - . >"$dest/$v.tgz"
    done
    tar -czf "$dest/install.tgz" .
    (cd "$dest" && sha256sum ./*.tgz >SHA256SUMS && sha256sum -c SHA256SUMS)
    ;;
restore)
    (cd "$dest" && sha256sum -c SHA256SUMS)
    test -f "$dest/data.tgz"
    present=$("$engine" volume ls --format '{{.Name}}')
    for v in $volumes pgpass; do
        if printf '%s\n' "$present" | grep -Fxq "${project}_$v"; then
            echo "Target volume already exists: ${project}_$v" >&2; exit 1
        fi
    done
    for v in $volumes; do
        [ -f "$dest/$v.tgz" ] || continue
        "$engine" volume create --label "com.docker.compose.project=$project" \
            --label "com.docker.compose.volume=$v" --label "io.podman.compose.project=$project" \
            "${project}_$v" >/dev/null
        "$engine" run --rm -i --no-healthcheck --network none --user 0 --entrypoint tar \
            --mount "type=volume,src=${project}_$v,dst=/volume" \
            "$helper" --numeric-owner -C /volume -xzf - <"$dest/$v.tgz"
    done
    ;;
*) echo 'Usage: backup.sh backup|restore PROJECT ABSOLUTE_BACKUP_DIR' >&2; exit 2;;
esac
