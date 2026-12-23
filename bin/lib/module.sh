#!/usr/bin/env bash
# module.sh — sdkwork-api-cloud-gateway bin/ wiring (MODULE_BIN_SPEC.md §3).
# Only module identity, constants, and repo-command delegation live here.
# Every shared primitive (remote execution, packaging, checksums) comes from
# sdkwork-specs/bin/lib/sdkwork-common.sh.

SDKWORK_MODULE_ID="sdkwork-api-cloud-gateway"
SDKWORK_IMAGE_NAME="sdkwork-api-cloud-gateway"
SDKWORK_APP_TYPES="server"

# Operations wiring (OPERATIONS_SPEC.md): the compose service carrying the
# readiness healthcheck (/readyz), the probe path used by doctor/release
# verification, and the per-environment host port it is published on
# (DOCKER_SPEC.md §3).
SDKWORK_PRIMARY_SERVICE="gateway"
SDKWORK_HEALTH_PATH="/readyz"
SDKWORK_CONFIG_ENV_SUBDIR="env"

# Resolve only the install bundle for the explicitly selected OEM and immutable
# release tag. Never fall back to "newest by mtime": a local workspace can hold
# several OEM bundles, and selecting a sibling brand's artifact is a release
# error. The legacy version-only path is considered only when its embedded OEM
# env proves it belongs to the requested domain.
sdkwork_module_install_bundle_dir() {
  local base legacy domain tag env_file
  base="${SDKWORK_MODULE_ROOT}/dist/docker-install"
  [ -f "${SDKWORK_MODULE_ROOT}/etc/oem/oem.catalog.json" ] || {
    sdkwork_newest_install_bundle "${base}"
    return 0
  }
  domain="${SDKWORK_BIN_OEM_DOMAIN:-}"
  [ -n "${domain}" ] || return 0
  tag="${SDKWORK_BIN_IMAGE_TAG:-${SDKWORK_IMAGE_TAG_DEFAULT}}"
  local exact="${base}/${domain}/sdkwork-api-cloud-gateway-${domain}-${tag}.bundle"
  if [ -d "${exact}" ]; then
    printf '%s' "${exact}"
    return 0
  fi
  legacy="${base}/sdkwork-api-cloud-gateway-install-${tag}.bundle"
  env_file="${legacy}/oem/${SDKWORK_BIN_ENVIRONMENT:-production}.env"
  if [ -d "${legacy}" ] && [ -f "${env_file}" ] \
     && grep -Fqx "SDKWORK_OEM_DOMAIN=${domain}" "${env_file}"; then
    printf '%s' "${legacy}"
  fi
}

# Source-tree env dir; used for --dry-run rendering and by config.sh.
sdkwork_module_local_env_dir() {
  printf '%s/docker/env' "${SDKWORK_MODULE_ROOT}"
}

# Host port publishing the gateway container port 3900 for an environment.
sdkwork_module_health_port() {
  case "${1:-}" in
    development) printf '3910' ;;
    test)        printf '3911' ;;
    staging)     printf '3912' ;;
    demo)        printf '3914' ;;
    production)  printf '3913' ;;
    *)           printf '' ;;
  esac
}

# Authoritative image tag for the doctor image-drift check: the deployed
# bundle's image.env (deploy.sh resolves the bundle tag ahead of the env-file
# GATEWAY_IMAGE, which is decorative in bundle layout).
sdkwork_module_expected_image_tag() {
  local image_env tag
  image_env="$(sdkwork_remote_bundle_dir)/image.env"
  sdkwork_remote_file_exists "${SDKWORK_BIN_HOST}" "${image_env}" || return 0
  tag="$(sdkwork_remote_read_file "${SDKWORK_BIN_HOST}" "${image_env}" 2>/dev/null \
    | sed -n 's/^SDKWORK_API_CLOUD_GATEWAY_IMAGE_TAG=//p' | tail -1 | tr -d '\r')"
  [[ -n "${tag}" ]] && printf '%s' "${tag}"
  return 0
}

# Delegates to the repository's canonical deployment validator.
sdkwork_module_config_validate() {
  local env_file="$1"
  sdkwork_local_run node scripts/validate-docker-deployment.mjs --env-file "${env_file}"
}

# Verify that the local install bundle selected for deployment carries the
# explicitly requested OEM identity before any backup, push, SSH, or container
# mutation. The shared docker-deploy entrypoint invokes this hook when present.
sdkwork_module_verify_oem_bundle() {
  local bundle="$1" environment="$2" selected="${3:-}"
  local oem_env key domain binding manifest
  if [ ! -d "${bundle}" ]; then
    return 0
  fi
  [ -f "${SDKWORK_MODULE_ROOT}/etc/oem/oem.catalog.json" ] || return 0
  oem_env="${bundle}/oem/${environment}.env"
  manifest="${bundle}/oem/manifest.json"
  if [ ! -f "${oem_env}" ] || [ ! -f "${manifest}" ]; then
    sdkwork_die "${SDKWORK_BIN_E_STATE}" \
      "install bundle is missing OEM release identity (${oem_env}); repackage the selected OEM before deploying"
  fi
  [ -n "${selected}" ] || sdkwork_die "${SDKWORK_BIN_E_ENV}" \
    "OEM deployment requires --oem-domain <domain> before bundle verification"
  selected="$(printf '%s' "${selected}" | tr '[:upper:]' '[:lower:]' | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
  key="$(sed -n 's/^SDKWORK_OEM=//p' "${oem_env}" | tail -1 | tr -d '\r')"
  domain="$(sed -n 's/^SDKWORK_OEM_DOMAIN=//p' "${oem_env}" | tail -1 | tr -d '\r' | tr '[:upper:]' '[:lower:]')"
  binding="$(sed -n 's/^SDKWORK_OEM_BINDING_SHA256=//p' "${oem_env}" | tail -1 | tr -d '\r')"
  [ -n "${key}" ] && [ -n "${domain}" ] || sdkwork_die "${SDKWORK_BIN_E_STATE}" \
    "install bundle OEM identity is incomplete: ${oem_env}"
  [[ "${binding}" =~ ^[a-f0-9]{64}$ ]] || sdkwork_die "${SDKWORK_BIN_E_STATE}" \
    "install bundle OEM binding digest is invalid: ${oem_env}"
  [ "${selected}" = "${domain}" ] || sdkwork_die "${SDKWORK_BIN_E_ENV}" \
    "OEM domain mismatch: requested ${selected}, local bundle is bound to ${domain}"
  grep -Fq "\"key\": \"${key}\"" "${manifest}" \
    && grep -Fq "\"domain\": \"${domain}\"" "${manifest}" \
    && grep -Fq "\"bindingSha256\": \"${binding}\"" "${manifest}" \
    || sdkwork_die "${SDKWORK_BIN_E_STATE}" \
      "install bundle OEM manifest does not match selected ${key}/${domain}: ${manifest}"
  sdkwork_log "OEM bundle verified locally: ${key}/${domain} sha256=${binding}"
  sdkwork_log "OEM env configuration: ${oem_env}"
}

# Backup wiring (OPERATIONS_SPEC.md §5): the gateway's PostgreSQL connection
# lives under the GATEWAY_POSTGRES_* keys and names the database with _DB.
sdkwork_module_backup_db_env_prefix() {
  printf 'GATEWAY_POSTGRES'
}

sdkwork_module_backup_db_name_suffix() {
  printf '_DB'
}

# OEM production policy: preserve only the Docker installer package. Database
# dumps and runtime data volumes are deliberately out of scope, and the newest
# five installer packages are retained.
sdkwork_module_backup_profile() {
  printf 'installer-package'
}

sdkwork_module_backup_keep() {
  printf '5'
}

# Embedded dependency stacks (`--deps embedded`) publish no PostgreSQL port on
# the host, so the shared host-side pg_dump cannot reach the database. These
# hooks dump and restore inside the dependency container instead; ops-backup
# prefers them when they are defined.
sdkwork_module_backup_db_dump_script() {
  local env_file="$1" file="$2" environment container
  environment="$(basename "${env_file}")"
  environment="${environment%.env}"
  container="${SDKWORK_MODULE_ID}-${environment}-deps-postgres-1"
  cat <<EOF
set -a; . $(printf '%q' "${env_file}"); set +a
CONTAINER=$(printf '%q' "${container}")
docker ps --format '{{.Names}}' | grep -qx "\$CONTAINER" || {
  echo "FATAL: embedded postgres container \$CONTAINER is not running" >&2
  exit 1
}
docker exec "\$CONTAINER" sh -lc 'pg_dump -U "\$POSTGRES_USER" -d "\$POSTGRES_DB" -Fc' > $(printf '%q' "${file}")
EOF
}

sdkwork_module_backup_db_restore_script() {
  local env_file="$1" file="$2" environment container
  environment="$(basename "${env_file}")"
  environment="${environment%.env}"
  container="${SDKWORK_MODULE_ID}-${environment}-deps-postgres-1"
  cat <<EOF
set -a; . $(printf '%q' "${env_file}"); set +a
CONTAINER=$(printf '%q' "${container}")
docker ps --format '{{.Names}}' | grep -qx "\$CONTAINER" || {
  echo "FATAL: embedded postgres container \$CONTAINER is not running" >&2
  exit 1
}
docker exec -i "\$CONTAINER" sh -lc 'pg_restore -U "\$POSTGRES_USER" -d "\$POSTGRES_DB" --clean --if-exists' < $(printf '%q' "${file}")
EOF
}

# ----------------------------------------------------------------------------
# Native installer packaging (apps-pkg-installer.sh, MODULE_BIN_SPEC.md §4.9)
# ----------------------------------------------------------------------------
sdkwork_installer_app() {
  local app_type="$1" platform="$2" environment="$3" profile="$4" out="$5" arch="$6" format="$7"
  case "${app_type}:${platform}" in
    server:linux)
      # Host-native channel: the gateway ships a self-contained server
      # package (scripts/package-server.mjs); there is no deb/rpm builder,
      # so other formats fall back to the container channel guidance.
      case "${format}" in
        ""|tar|tar.gz)
          sdkwork_local_run node scripts/package-server.mjs package \
            --deployment-profile "${profile}" --version "${SDKWORK_IMAGE_TAG_DEFAULT}"
          sdkwork_collect_artifact "${SDKWORK_MODULE_ROOT}/dist" "${out}" '*.tar.gz' ;;
        *)
          sdkwork_die "${SDKWORK_BIN_E_STATE}" \
            "sdkwork-api-cloud-gateway has no '${format}' installer builder; use the container channel: bin/docker-image.sh save && bin/docker-deploy.sh install --environment ${environment}" ;;
      esac ;;
    server:*)
      sdkwork_die "${SDKWORK_BIN_E_STATE}" \
        "sdkwork-api-cloud-gateway ships host-native packages for Linux only; '${platform}' server delivery is the container image channel (bin/docker-image.sh save)" ;;
    *)
      sdkwork_die "${SDKWORK_BIN_E_ENV}" \
        "app type '${app_type}' has no native installer channel (declared: ${SDKWORK_APP_TYPES})" ;;
  esac
}

# ----------------------------------------------------------------------------
# Container image (docker-image.sh build)
# ----------------------------------------------------------------------------
# ----------------------------------------------------------------------------
# Marketplace catalog staged into the image
# ----------------------------------------------------------------------------
# The release image ships the mirrored SkillHub catalog so a deploy fills
# /admin/skill from the image itself. The catalog is data, not source (about
# 101 MB compressed), so it is built from the sibling sdkwork-skills workspace
# on every image build instead of being committed here. The build still
# succeeds without it: the entrypoint then logs that the marketplace keeps the
# nine seeded packages.
#
#   SDKWORK_SKILLS_CATALOG_DIST      use this bundle instead of building one
#   SDKWORK_SKILLS_CATALOG_REFRESH=auto   rebuild only when catalog sources are newer (default)
#   SDKWORK_SKILLS_CATALOG_REFRESH=false  keep the bundle already built
#   SDKWORK_SKILLS_CATALOG_REFRESH=true   force a full gzip-9 rebuild
#   SDKWORK_SKILLS_CATALOG_SYNC=true      crawl the live market before staging
#   SDKWORK_SKILLS_CATALOG_LOADER    loader binary for the image (defaults to
#                                    the bundle workspace's release build)
sdkwork_skills_catalog_bundle() {
  local skills_root bundle refresh manifest source_root candidate stale=0
  local -a build_args
  skills_root="${SDKWORK_SKILLS_REPO:-$(cd "${SDKWORK_MODULE_ROOT}/../sdkwork-skills" 2>/dev/null && pwd || true)}"
  bundle="${SDKWORK_SKILLS_CATALOG_DIST:-${skills_root:+${skills_root}/dist/skills-catalog}}"
  refresh="${SDKWORK_SKILLS_CATALOG_REFRESH:-auto}"
  source_root="${SDKWORK_SKILLS_CATALOG_SOURCE:-${skills_root}/var/skillhub-catalog}"

  if [[ -n "${SDKWORK_SKILLS_CATALOG_DIST:-}" ]]; then
    sdkwork_log "skills catalog: explicit bundle ${bundle}"
    return 0
  fi
  if [[ -z "${skills_root}" || ! -f "${skills_root}/scripts/skillhub/build-catalog-bundle.mjs" ]]; then
    sdkwork_log "skills catalog: no sdkwork-skills workspace beside this repository; the image ships the skills schema and seeds only"
    return 0
  fi
  manifest="${bundle}/catalog.manifest.json"
  if [[ -f "${manifest}" ]]; then
    if [[ "${refresh}" == "false" ]]; then
      sdkwork_log "skills catalog: reusing ${bundle}"
      return 0
    fi
    if [[ "${refresh}" == "auto" ]]; then
      if [[ -f "${source_root}/skills.ndjson" ]]; then
        for candidate in \
          "${source_root}/skills.ndjson" \
          "${source_root}/categories.json" \
          "${source_root}/counts.json" \
          "${skills_root}/database/ddl/baseline/postgres/0001_skills_baseline.sql" \
          "${skills_root}/database/migrations/postgres/0006_skills_market_snapshot.up.sql" \
          "${skills_root}/database/manifest.json" \
          "${skills_root}"/database/seeds/common/*.sql; do
          if [[ -f "${candidate}" && "${candidate}" -nt "${manifest}" ]]; then
            stale=1
            break
          fi
        done
        if [[ "${stale}" == "0" ]]; then
          sdkwork_log "skills catalog: reusing ${bundle} (sources unchanged)"
          return 0
        fi
      fi
    fi
  fi
  if [[ "${SDKWORK_SKILLS_CATALOG_SYNC:-false}" == "true" ]]; then
    sdkwork_log "skills catalog: syncing the live market before staging"
    ( cd "${skills_root}" && node scripts/skillhub/sync.mjs update ) \
      || sdkwork_log "skills catalog: live sync failed; staging the previous snapshot"
  fi
  sdkwork_log "skills catalog: building ${bundle}"
  build_args=(scripts/skillhub/build-catalog-bundle.mjs --out "${bundle}")
  if [[ -n "${SDKWORK_SKILLS_CATALOG_SOURCE:-}" ]]; then
    build_args+=(--source "${SDKWORK_SKILLS_CATALOG_SOURCE}")
  fi
  if ! ( cd "${skills_root}" && node "${build_args[@]}" ); then
    sdkwork_log "skills catalog: bundle build failed; the image will report a missing catalog at boot"
    return 0
  fi
  if [[ -z "${SDKMORK_SKILLS_CATALOG_LOADER:-}" ]]; then
    local candidate
    for candidate in \
      "${skills_root}/target/release/sdkwork-skills-catalog-sync" \
      "${skills_root}/target/x86_64-unknown-linux-gnu/release/sdkwork-skills-catalog-sync" \
      "${skills_root}/target/debug/sdkwork-skills-catalog-sync"; do
      if [[ -f "${candidate}" ]]; then
        export SDKMORK_SKILLS_CATALOG_LOADER="${candidate}"
        break
      fi
    done
  fi
  sdkwork_log "skills catalog: $(grep -o '"rows": [0-9]*' "${bundle}/catalog.manifest.json" | head -1) staged for the image"
}

sdkwork_image_build() {
  local ref="$1" tag="$2"
  local domain="${SDKWORK_BIN_OEM_DOMAIN:-${SDKWORK_OEM_DOMAIN:-}}"
  if [ -n "${SDKWORK_IMAGE_BUILD_CONTAINER:-}" ]; then
    local inner=(
      bash "${SDKWORK_MODULE_ROOT}/bin/docker-image.sh" build
      --image-tag "${tag}"
    )
    if [ -n "${domain}" ]; then inner+=(--oem-domain "${domain}"); fi
    sdkwork_build_container_run "${SDKWORK_IMAGE_BUILD_CONTAINER}" "${inner[@]}"
    return 0
  fi
  local build_args=(
    scripts/build-api-cloud-gateway-container.mjs
    --tag "${ref}"
    --deployment-profile standalone
    --version "${tag}"
  )
  if [ -n "${domain}" ]; then build_args+=(--oem-domain "${domain}"); fi
  if [[ "${SDKWORK_BIN_DRY_RUN:-0}" == "1" ]]; then
    sdkwork_log "dry-run: node ${build_args[*]}"
    return 0
  fi
  sdkwork_skills_catalog_bundle
  # Call the packager directly so an offline build does not require pnpm to
  # bootstrap its package-manager version inside an ephemeral build container.
  # The gateway container build takes the FULL image reference as --tag: its
  # own default ('sdkwork-api-cloud-gateway:local') carries no registry, so the
  # canonical ref is passed explicitly to satisfy DOCKER_SPEC.md §2.1.
  sdkwork_local_run node "${build_args[@]}"
}

# One-command container/OEM release. The Node orchestrator owns phase
# sequencing and prints a stable plan; every build, package, and deploy step
# still goes through the canonical bin/ entrypoints.
sdkwork_release_container() {
  local environment="$1" domain="$2" version="$3" build_container="$4"
  local replicas="$5" deps="$6"
  local -a args=(
    scripts/oem-release.mjs
    --environment "${environment}"
    --replicas "${replicas}"
  )
  if [ -n "${domain}" ]; then args+=(--oem-domain "${domain}"); fi
  if [ -n "${version}" ]; then args+=(--version "${version}"); fi
  if [ -n "${build_container}" ]; then args+=(--build-container "${build_container}"); fi
  if [ -n "${deps}" ]; then args+=(--deps "${deps}"); fi
  if [ "${SDKWORK_BIN_DRY_RUN}" == "1" ]; then args+=(--dry-run); fi
  # Let the orchestrator print the complete phase plan itself while keeping
  # shared dry-run semantics for every command it would execute.
  if [ "${SDKWORK_BIN_DRY_RUN}" == "1" ]; then
    ( SDKWORK_BIN_DRY_RUN=0; sdkwork_local_run node "${args[@]}" )
  else
    sdkwork_local_run node "${args[@]}"
  fi
}

# ----------------------------------------------------------------------------
# Application build (apps-build.sh)
# ----------------------------------------------------------------------------
sdkwork_build_app() {
  local app_type="$1" environment="$2" profile="$3"
  case "${app_type}" in
    server)
      sdkwork_local_run cargo build --release ;;
    *)
      sdkwork_die "${SDKWORK_BIN_E_ENV}" "unsupported app type '${app_type}' (declared: ${SDKWORK_APP_TYPES})" ;;
  esac
}

# ----------------------------------------------------------------------------
# Application packaging (apps-package.sh)
# ----------------------------------------------------------------------------
sdkwork_package_app() {
  local app_type="$1" environment="$2" profile="$3" out="$4"
  case "${app_type}" in
    server)
      # package-server.mjs builds the release binaries itself (cargo) unless
      # --skip-build is passed; there is no --out option — the archive lands in
      # dist/server/ and is collected into --out afterwards.
      local version="${SDKWORK_IMAGE_TAG_DEFAULT:-0.1.0}"
      sdkwork_local_run node scripts/package-server.mjs package \
        --deployment-profile "${profile}" --version "${version}"
      sdkwork_collect_artifact "${SDKWORK_MODULE_ROOT}/dist/server" "${out}" \
        "*${version}*.tar.gz" '*.tar.gz' ;;
    *)
      sdkwork_die "${SDKWORK_BIN_E_ENV}" "unsupported app type '${app_type}'" ;;
  esac
}

# ----------------------------------------------------------------------------
# Application deployment (apps-deploy.sh)
# ----------------------------------------------------------------------------
sdkwork_deploy_app() {
  local app_type="$1" action="$2" environment="$3" profile="$4" host="$5"
  case "${app_type}" in
    server)
      local service="sdkwork-api-gateway.service"
      local staging="/opt/deploy/${SDKWORK_MODULE_ID}/packages"
      case "${action}" in
        status)
          sdkwork_service_status "${host}" "${service}" ;;
        install|upgrade)
          # The server package ships a single production config template
          # (RELEASE_CONFIG_TEMPLATES in package-server.mjs), so the host-native
          # channel is production-only; every other environment is delivered by
          # the container bundle behind sdkwork-webserver.
          [[ "${environment}" == "production" ]] || sdkwork_die "${SDKWORK_BIN_E_STATE}" \
            "the host-native server package covers production only (got '${environment}'); use bin/docker-deploy.sh install --environment ${environment}"
          local archive base stage_dir
          archive="$(sdkwork_require_artifact "${SDKWORK_MODULE_ROOT}/dist/server" '*.tar.gz' \
                     "run: bin/apps-package.sh server ${environment}")"
          base="$(basename "${archive}")"
          stage_dir="${base%.tar.gz}"
          if [ -f "${SDKWORK_MODULE_ROOT}/etc/oem/oem.catalog.json" ]; then
            local selected_oem package_oem_manifest
            selected_oem="${SDKWORK_BIN_OEM_DOMAIN:-${SDKWORK_OEM_DOMAIN:-}}"
            [ -n "${selected_oem}" ] || sdkwork_die "${SDKWORK_BIN_E_ENV}" \
              "OEM host-native deployment requires --oem-domain <domain>"
            selected_oem="$(printf '%s' "${selected_oem}" | tr '[:upper:]' '[:lower:]')"
            package_oem_manifest="$(tar -xOf "${archive}" "${stage_dir}/oem/manifest.json" 2>/dev/null || true)"
            [ -n "${package_oem_manifest}" ] || sdkwork_die "${SDKWORK_BIN_E_STATE}" \
              "host-native package is missing OEM release identity: ${archive}"
            printf '%s' "${package_oem_manifest}" | grep -Fq "\"domain\": \"${selected_oem}\"" \
              || sdkwork_die "${SDKWORK_BIN_E_ENV}" \
                "host-native package OEM mismatch: requested ${selected_oem}"
            sdkwork_log "OEM host-native package verified: ${selected_oem} (${stage_dir}/oem/manifest.json)"
          fi
          # Requires a remote account with root privileges (systemd + /opt install).
          sdkwork_push_dir "${host}" "$(dirname "${archive}")" "${staging}"
          sdkwork_remote_in_dir "${host}" "${staging}" tar -xzf "${base}" -C "${staging}"
          local seed_arg=""
          if [ "${SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START:-false}" = "true" ]; then
            seed_arg="--seed-on-start"
          fi
          sdkwork_remote_in_dir "${host}" "${staging}/${stage_dir}" \
            bash install/install-ubuntu.sh --environment production --deployment-profile "${profile}" ${seed_arg}
          sdkwork_service_enable_now "${host}" "${service}" ;;
        rollback)
          sdkwork_die "${SDKWORK_BIN_E_STATE}" \
            "the host-native server package keeps no install history; package the previous version (bin/apps-package.sh server ${environment}) and re-run 'bin/apps-deploy.sh server install ${environment}'" ;;
      esac ;;
    *)
      sdkwork_die "${SDKWORK_BIN_E_ENV}" "unsupported app type '${app_type}'" ;;
  esac
}
