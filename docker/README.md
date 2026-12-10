# Docker deployment assets

Multi-environment standalone container deployment for WSL Ubuntu / Linux hosts.

## Layout parity with Ubuntu install

`topology.applicationCode` = `api-gateway` (APPLICATION_DEPLOY_LAYOUT_SPEC).
Container mounts use the **same** FHS paths as `bin/packaging/install-ubuntu.sh`:

| Purpose | Path |
| --- | --- |
| Config | `/etc/sdkwork/api-gateway/config.toml` |
| Process env (host install) | `/etc/sdkwork/api-gateway/api-gateway.env` |
| Secrets (container) | `/run/secrets/sdkwork/api-gateway` |
| Secrets (host install) | `/etc/sdkwork/api-gateway/secrets/` |
| Data | `/var/lib/sdkwork/api-gateway` |
| Install root | `/opt/sdkwork/api-gateway` |

Host-side override for containers: `docker/config/config.toml` →
`/etc/sdkwork/api-gateway/config.toml`.

## Boundary: sdkwork-webserver owns public reverse proxy

`sdkwork-webserver` is an **independent** Docker deployment. This gateway
composition:

- does **not** start sdkwork-webserver
- does **not** install nginx site mappings
- exposes only `GATEWAY_HOST_PORT` → container `GATEWAY_CONTAINER_PORT`
  (default `3900`; `8080` when attached to `sdkwork-webserver`) for health and
  for sdkwork-webserver to reverse-proxy

## Deployment profile: embedded vs split

One image serves both topologies. `GATEWAY_DEPLOYMENT_PROFILE=standalone|cloud`
is published inside the container as the canonical `SDKWORK_DEPLOYMENT_PROFILE`
axis every embedded Rust SDK consumer reads (`APP_SDK_INTEGRATION_SPEC` §5.2).
Keep it `standalone` for the all-in-one image: dependency surfaces are composed
in-process, so the agents → Cloud Router turn dispatches in-process and never
dials a loopback port. This is why the deployment works unchanged on any
container port (`3900`, `8080`, …) and behind any public domain: there is no
intra-process HTTP hop to configure. Set `cloud` only when the dependency
surfaces are genuinely separate services with authored absolute URLs.

The gateway binary also publishes the canonical value itself at startup from the
application-scoped alias, so a launcher that forgets `GATEWAY_DEPLOYMENT_PROFILE`
still resolves one consistent mode.

## HTTP service registry

The gateway registers every composed HTTP surface for **each instance and
port** in the database-backed registry (`DISCOVERY_SPEC.md` §12.1) and heartbeats
the lease (`GATEWAY_DISCOVERY_HTTP_REGISTRY_ENABLED`, default `true`). Peer
backend SDKs resolve base URLs from the same table, so a new domain, cluster, or
container port needs no hard-coded SDK URL.

| Key | Meaning |
| --- | --- |
| `GATEWAY_DISCOVERY_NAMESPACE` | Registry partition (default `platform`). |
| `GATEWAY_DISCOVERY_HTTP_REGISTRY_ENABLED` | `false` disables registration and registry-first resolution. |
| `GATEWAY_PRIVATE_HTTP_URL` | Authored LAN origin published to the cluster registry (`http://10.0.0.5:8080`); empty auto-detects a non-loopback IPv4. The public edge domain is not registered. |
| `GATEWAY_ADVERTISE_IP` | Explicit LAN IP combined with the bound port (used when the private URL is empty). |
| `GATEWAY_DISCOVERY_LOAD_BALANCER` | `priority` (default), `round_robin`, `random`, `weighted_random`. |
| `GATEWAY_REGISTRY_PRIORITY` | Registration priority (default `100`; lower is preferred). |
| `GATEWAY_REGISTRY_WEIGHT` | Registration weight (default `100`; relative traffic inside a tier). |
| `GATEWAY_DISCOVERY_DATABASE_URL` | Optional dedicated registry database; empty reuses `SDKWORK_DATABASE_URL`. All services in one environment must point at the same registry database. |

A registry outage is fail-open: the gateway keeps serving and consumers degrade
to the authored topology values. `cargo test -p sdkwork-discovery-client` covers
idempotent registration, heartbeat expiry, QoS ordering, and failure demotion.
Full operator runbook:
[`docs/guides/operator/HTTP_SERVICE_REGISTRY.md`](../docs/guides/operator/HTTP_SERVICE_REGISTRY.md).

## Default dependencies: external PostgreSQL + Redis (no password)

Per `RUNTIME_DIRECTORY_SPEC` §4.5, production-like containers use external
PostgreSQL and Redis. Defaults:

- PostgreSQL: `host.docker.internal:5432`
- Redis: `host.docker.internal:6379` (canonical host port, `DEPLOYMENT_SPEC.md` §6.1), **empty password**

Optional in-compose databases:

```bash
docker compose --profile embedded \
  -f docker-compose.yml -f docker-compose.embedded.yml up -d
```

## Quick start

The operator channel is the `bin/` nine-entrypoint family (`MODULE_BIN_SPEC.md`);
this directory holds the deployment assets those entrypoints drive.

```bash
# 1. (Optional) pre-provision host databases (sdkwork_ai_dev/test/staging/prod).
#    Install/start also runs --provision-databases, --bootstrap-databases, and
#    --migrate-databases, so a fresh host can instead supply
#    GATEWAY_POSTGRES_ADMIN_* in the env file.
#    Optional seed phase: SDKWORK_API_CLOUD_GATEWAY_SEED_ON_START=true runs
#    --seed-databases after migration (default off).
pnpm db:postgres:provision

# 2. Configure secrets (docker/env/<environment>.env from *.env.example)

# 3. Build the image and deploy via bin/ (external PG/Redis; no nginx)
bin/docker-image.sh build
bin/docker-deploy.sh install --environment development
bin/docker-deploy.sh install --environment production --yes --replicas 3
bin/docker-deploy.sh status  --environment production
```

## Local debugging CORS (loopback-only exception)

`CORS_SPEC.md` section 4.2 keeps loopback origins out of production-like
profiles, so a browser console served by a local dev server (for example the
`sdkwork-enterprise-admin` PC console on `http://127.0.0.1:4173`) cannot call a
deployed edge cross-origin. `GATEWAY_CORS_LOCAL_DEBUG_ORIGINS` is the explicit
exception and is **loopback-only by construction**:

- Every entry must be an exact `http(s)://localhost:<port>`,
  `http(s)://127.0.0.1:<port>` or `http(s)://[::1]:<port>` origin, or the
  loopback port wildcard `http(s)://localhost:*` (same for `127.0.0.1` and
  `[::1]`) that admits every port on the same machine. The gateway rejects
  remote hosts, credentials, paths and queries at startup, so the switch can
  never widen the allowlist beyond the machine that asked.
- The packaged templates **temporarily** enable the whole loopback port range
  (`http://localhost:*,https://localhost:*,http://127.0.0.1:*,https://127.0.0.1:*,http://[::1]:*,https://[::1]:*`)
  so a local dev server never has to re-declare its port. Set the key empty
  (`GATEWAY_CORS_LOCAL_DEBUG_ORIGINS=`) in `docker/env/<environment>.env` to
  restore the strict profile: the single-node `docker-compose.yml` uses an
  unset-only fallback, so an explicitly empty value stays empty, and the
  install-bundle compose takes the value from the environment file (its own
  default is empty).
- A production-like deployment logs a startup warning while the allowance is
  non-empty. It never modifies `GATEWAY_CORS_ALLOWED_ORIGINS`, the registered
  console host pattern, or the admin-managed dynamic policy.

The preferred local workflow remains same-origin API fan-out (the console's own
Vite proxy); the loopback allowance exists for the cases that must speak to the
deployed edge directly.

## Port and domain matrix

Each environment supports N gateway instances. Instance `i` publishes
`GATEWAY_HOST_PORT + (i - 1) * 10` -> container `:3900` (deterministic,
collision-free across environments). See
[`docs/guides/operator/docker-install.md`](../docs/guides/operator/docker-install.md).

| Environment | Base host port (instance 1) | Database | Domains (proxied by sdkwork-webserver) |
| --- | --- | --- | --- |
| development | 3910 | `sdkwork_ai_dev` | `api-dev.{sdkwork,birdcoder,dtupay}.com` |
| test | 3911 | `sdkwork_ai_test` | `api-test.{sdkwork,birdcoder,dtupay}.com` |
| staging | 3912 | `sdkwork_ai_staging` | `api-staging.{sdkwork,birdcoder,dtupay}.com` |
| demo | 3914 | `sdkwork_ai_demo` | `api-demo.{sdkwork,birdcoder,dtupay}.com` |
| production | 3913 | `sdkwork_ai_prod` | `api.{sdkwork,birdcoder,dtupay}.com` |

## Commands

Operator channel — `bin/` only (`MODULE_BIN_SPEC.md`; see
`docs/guides/operator/docker-install.md` and `RELEASE_LIFECYCLE.md`):

| Operator command | Purpose |
| --- | --- |
| `bin/docker-image.sh build` | Build the unified environment-neutral image |
| `bin/docker-image.sh save / load` | Offline image transport (tar.gz + sha256) |
| `bin/docker-deploy.sh install/upgrade --environment <env> [--host ...] [--replicas N]` | Deploy the bundle: any environment, N instances, health-gated |
| `bin/docker-deploy.sh rollback / status / logs / stop / start / restart / down` | Day-2 operations |
| `bin/config.sh list/show/get/set/diff/validate` | Deployed configuration (secrets redacted) |
| `bin/doctor.sh --environment <env>` | Aggregated diagnostics |
| `bin/backup.sh create/list/verify/restore` | Backup and restore |

Internal implementation (invoked by `bin/`, not an operator surface):
`scripts/build-api-cloud-gateway-container.mjs` (image build),
`scripts/docker/package-install-bundle.mjs` (bundle packaging),
`bin/docker-bundle-deploy.sh` / `bin/docker-bundle-release.sh` /
`bin/docker-bundle-prepare-envs.sh` (bundle executor sources; the packager copies
them to the bundle root as `deploy.sh` / `release.sh` / `prepare-envs.sh`),
`bin/host/prepare-host.sh` (host PostgreSQL + Redis; also issues the host CA and
writes `docker/ca/postgres-ca-bundle.crt`),
`bin/host/provision-external-databases.sh` (database provisioning, reads
`bin/host/external-schema.sql`),
`bin/host/bind-windows-hosts.ps1` (Windows hosts entries).

Space-level entrypoint (WSL / CI): `bash bin/build-gateway-docker.sh` in the
`sdkwork-space` root packages the same bundle.

Full operator guide: [`docs/guides/operator/docker-install.md`](../docs/guides/operator/docker-install.md).
