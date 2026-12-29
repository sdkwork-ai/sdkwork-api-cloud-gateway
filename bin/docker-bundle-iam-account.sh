#!/usr/bin/env bash
# Server-only adapter for the topology-neutral sdkwork-iam account operator.
set -euo pipefail

BUNDLE_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
IAM_ACCOUNT="$BUNDLE_ROOT/ops/iam-account.mjs"
APP_ACCESS_TOKEN_TOOL="$BUNDLE_ROOT/ops/app-access-token.mjs"
ENVIRONMENT="production"
ACTOR_PASSWORD_KEY=""
FORWARD_ARGS=()

die() {
  echo "iam-account: $*" >&2
  exit 2
}

if [[ "${1:-}" == "--help" && "$#" -eq 1 ]]; then
  exec node "$IAM_ACCOUNT" --help
fi

while [[ "$#" -gt 0 ]]; do
  case "$1" in
    --environment)
      [[ "$#" -ge 2 ]] || die "--environment requires production"
      ENVIRONMENT="$2"
      shift 2
      ;;
    --environment=*)
      ENVIRONMENT="${1#*=}"
      shift
      ;;
    --actor-password-env)
      [[ "$#" -ge 2 ]] || die "--actor-password-env requires an env-file key"
      ACTOR_PASSWORD_KEY="$2"
      shift 2
      ;;
    --actor-password-env=*)
      ACTOR_PASSWORD_KEY="${1#*=}"
      shift
      ;;
    --)
      shift
      FORWARD_ARGS+=("$@")
      break
      ;;
    *)
      FORWARD_ARGS+=("$1")
      shift
      ;;
  esac
done

[[ "${EUID:-$(id -u)}" -eq 0 ]] || die "run this command as root on the deployment server"
[[ "$ENVIRONMENT" == "production" ]] || die "this server adapter is restricted to production"

ENV_FILE="$BUNDLE_ROOT/env/$ENVIRONMENT.env"
OEM_FILE="$BUNDLE_ROOT/oem/$ENVIRONMENT.env"
[[ -r "$ENV_FILE" ]] || die "deployment env file is missing: $ENV_FILE"

env_value() {
  local key="$1"
  local file="$2"
  awk -v key="$key" '
    index($0, key "=") == 1 {
      value = substr($0, length(key) + 2)
      sub(/\r$/, "", value)
      print value
      exit
    }
  ' "$file"
}

PORT="$(env_value GATEWAY_HOST_PORT "$ENV_FILE")"
DATABASE_NAME="$(env_value GATEWAY_POSTGRES_DB "$ENV_FILE")"
CONSOLE_URL="$(env_value GATEWAY_IAM_LOGIN_BASE_URL "$ENV_FILE")"
BOOTSTRAP_APP_ID=""
if [[ -r "$OEM_FILE" ]]; then
  BOOTSTRAP_APP_ID="$(env_value SDKWORK_DEPLOY_APPLICATION_ID "$OEM_FILE")"
fi
if [[ -z "$BOOTSTRAP_APP_ID" ]]; then
  BOOTSTRAP_APP_ID="$(env_value GATEWAY_IAM_ALLOWED_AUDIENCES "$ENV_FILE")"
  BOOTSTRAP_APP_ID="${BOOTSTRAP_APP_ID%%,*}"
fi
BOOTSTRAP_APP_ID="${BOOTSTRAP_APP_ID:-sdkwork-api-cloud-gateway}"
BOOTSTRAP_TENANT_ID="$(env_value GATEWAY_IAM_TENANT_ID "$ENV_FILE")"
BOOTSTRAP_TENANT_ID="${BOOTSTRAP_TENANT_ID:-100001}"
PUBLIC_HOST=""
if [[ -r "$OEM_FILE" ]]; then
  PUBLIC_HOST="$(env_value SDKWORK_OEM_PUBLIC_HOSTS "$OEM_FILE")"
fi
PUBLIC_HOST="${PUBLIC_HOST%%,*}"

[[ "$PORT" =~ ^[0-9]+$ ]] || die "GATEWAY_HOST_PORT is missing or invalid in $ENV_FILE"
[[ -n "$DATABASE_NAME" ]] || die "GATEWAY_POSTGRES_DB is missing in $ENV_FILE"
[[ -n "$PUBLIC_HOST" ]] || die "SDKWORK_OEM_PUBLIC_HOSTS is missing in $OEM_FILE"

if [[ -z "$CONSOLE_URL" ]]; then
  CONSOLE_URL="https://platform.${PUBLIC_HOST#api.}"
fi

BASE_ARGS=(
  "--api-base-url" "http://127.0.0.1:${PORT}"
  "--console-url" "$CONSOLE_URL"
  "--host" "$PUBLIC_HOST"
  "--deployment-environment" "$ENVIRONMENT"
  "--database-name" "$DATABASE_NAME"
)

generate_bootstrap_token() {
  node "$APP_ACCESS_TOKEN_TOOL" generate \
    --app-id "$BOOTSTRAP_APP_ID" \
    --tenant-id "$BOOTSTRAP_TENANT_ID" \
    --organization-id 0 \
    --environment production \
    --deployment-profile cloud \
    --runtime-target browser \
    --permission-scope iam:self
}

if [[ -n "$ACTOR_PASSWORD_KEY" ]]; then
  [[ "$ACTOR_PASSWORD_KEY" =~ ^[A-Z][A-Z0-9_]*$ ]] || die "invalid actor password env key"
  ACTOR_PASSWORD="$(env_value "$ACTOR_PASSWORD_KEY" "$ENV_FILE")"
  [[ -n "$ACTOR_PASSWORD" ]] || die "actor password env key is empty: $ACTOR_PASSWORD_KEY"
  exec node "$IAM_ACCOUNT" "${FORWARD_ARGS[@]}" "${BASE_ARGS[@]}" \
    --bootstrap-token-file <(generate_bootstrap_token) \
    --actor-password-file <(printf '%s' "$ACTOR_PASSWORD") \
    --actor-login-scope enterprise
fi

exec node "$IAM_ACCOUNT" "${FORWARD_ARGS[@]}" "${BASE_ARGS[@]}" \
  --bootstrap-token-file <(generate_bootstrap_token)
