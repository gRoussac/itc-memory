#!/usr/bin/env bash
set -euo pipefail

exec ssh -T -o BatchMode=yes -o ClearAllForwardings=yes -- \
    "${ITC_MEMORY_MCP_SSH_HOST:-personal-memory-host}" \
    'exec "$HOME/.cargo/bin/itc-memory-mcp"'
