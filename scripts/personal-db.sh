#!/usr/bin/env bash
set -euo pipefail
umask 077

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
state="${PERSONAL_MEMORY_STATE:-$HOME/.config/personal-memory}"
project="${PERSONAL_MEMORY_PROJECT:-personal-memory}"
command_name="${1:-}"

if [[ -n "${PERSONAL_MEMORY_HOST:-}" && "$(hostname -s)" != "$PERSONAL_MEMORY_HOST" ]]; then
    echo "Run the personal database operator on the configured Docker host." >&2
    exit 2
fi

export PERSONAL_MEMORY_DATA="${PERSONAL_MEMORY_DATA:-$repo_root/postgres/data}"
if [[ "$PERSONAL_MEMORY_DATA" != /* ]]; then
    echo "PERSONAL_MEMORY_DATA must be an absolute path." >&2
    exit 2
fi

if [[ "$command_name" == init ]]; then
    mkdir -p -- "$state"
    chmod 700 -- "$state"
    for path in "$state/db-password" "$state/admin-password"; do
        if [[ ! -e "$path" ]]; then
            (set -o noclobber; openssl rand -hex 32 > "$path")
        fi
        [[ -s "$path" ]] || { echo "Empty credential at $path" >&2; exit 2; }
        chmod 600 -- "$path"
    done
    # The postgres user must traverse the mount root after the entrypoint drops
    # privileges. PostgreSQL owns and restricts the cluster directory inside it.
    mkdir -p -m 0711 -- "$PERSONAL_MEMORY_DATA"
    if [[ "$project" == personal-memory ]]; then
        cli_config="$HOME/.config/itc-memory/.env"
        mkdir -p -- "$(dirname -- "$cli_config")"
        if [[ ! -e "$cli_config" && ! -L "$cli_config" ]]; then
            (
                set -o noclobber
                printf '%s\n' \
                    ITC_MEMORY_POSTGRES_HOST=127.0.0.1 \
                    "ITC_MEMORY_POSTGRES_PORT=${PERSONAL_MEMORY_PORT:-6432}" \
                    ITC_MEMORY_POSTGRES_DB=personal_memory \
                    ITC_MEMORY_POSTGRES_USER=personal_memory \
                    "ITC_MEMORY_POSTGRES_PASSWORD=$(< "$state/db-password")" \
                    ITC_MEMORY_ALLOW_HOSTED=false > "$cli_config"
            )
        fi
    fi
    exit 0
fi

PERSONAL_APP_PASSWORD="$(< "$state/db-password")"
PERSONAL_ADMIN_PASSWORD="$(< "$state/admin-password")"
export PERSONAL_APP_PASSWORD PERSONAL_ADMIN_PASSWORD
compose=(docker compose --project-name "$project" --file "$repo_root/docker/personal-compose.yml")

case "$command_name" in
    check) "${compose[@]}" config --quiet ;;
    up) "${compose[@]}" up -d --wait --wait-timeout 180 postgres ;;
    status) "${compose[@]}" ps postgres ;;
    restart) "${compose[@]}" restart postgres ;;
    backup)
        mkdir -p -- "$state/backups"
        output="$(mktemp "$state/backups/personal-memory-$(date -u +%Y%m%dT%H%M%SZ)-XXXXXXXX.dump")"
        trap 'if [[ -n "${output:-}" ]]; then rm -- "$output"; fi' EXIT
        "${compose[@]}" exec -T postgres pg_dump -U personal_admin -d personal_memory -Fc --no-owner --no-acl > "$output"
        printf '%s\n' "$output"
        output=
        ;;
    restore-test)
        if [[ $# != 3 || ! -f "$2" || ! "$3" =~ ^personal_restore_[a-z0-9_]{1,45}$ ]]; then
            echo "Usage: $0 restore-test DUMP personal_restore_NAME" >&2
            exit 2
        fi
        "${compose[@]}" exec -T postgres createdb -U personal_admin -O personal_memory "$3"
        "${compose[@]}" exec -T postgres psql -U personal_admin -d postgres \
            -v ON_ERROR_STOP=1 -c "REVOKE CONNECT ON DATABASE $3 FROM PUBLIC"
        "${compose[@]}" exec -T postgres pg_restore -U personal_admin -d "$3" \
            --role=personal_memory --no-owner --no-acl --single-transaction < "$2"
        printf 'Restored to %s\n' "$3"
        ;;
    *)
        echo "Usage: $0 {init|check|up|status|restart|backup|restore-test DUMP personal_restore_NAME}" >&2
        exit 2
        ;;
esac
