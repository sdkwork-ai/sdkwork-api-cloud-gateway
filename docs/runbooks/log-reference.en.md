# Log Runbook (sdkwork-api-cloud-gateway)

Log policy (OPERATIONS_SPEC.md §2): `json-file` driver, `max-size 50m`,
`max-file 3`; services write their primary stream to stdout/stderr. Read logs through
`docker compose logs` — never open `/var/lib/docker/containers/...` directly.

## 1. Reading logs (bounded by default, never hangs)

```bash
bin/docker-deploy.sh logs --environment demo                       # instance 1, last 200 lines
bin/docker-deploy.sh logs --environment demo --tail 1000
bin/docker-deploy.sh logs --environment demo --since 15m
bin/docker-deploy.sh logs --environment demo --instance 2
bin/docker-deploy.sh logs --environment demo --service sdkwork-api-cloud-gateway
bin/docker-deploy.sh logs --environment demo --follow              # opt-in streaming
```

## 1.1 Dedicated error file (error.log)

The process also mirrors every `ERROR` event into a dedicated file; stdout keeps the
complete level stream. Read this file for a full failure trail instead of scanning
access logs:

| Runtime | Default path |
|---|---|
| Container (`api-gateway` runtime user) | `/var/log/sdkwork/api-gateway/error.log` |
| Linux service (release) | `/var/log/sdkwork/api-gateway/error.log` |
| Local development (debug) | `~/.sdkwork/api-gateway/dev/logs/error.log` |

Override chain (highest first): TOML `[observability.errorLog]` `directory`,
`SDKWORK_API_GATEWAY_LOG_DIR`, `SDKWORK_LOG_DIR`. Disable with `enabled = false` or
`SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_ENABLED=false`.

```bash
docker exec <container> tail -n 200 /var/log/sdkwork/api-gateway/error.log
docker cp <container>:/var/log/sdkwork/api-gateway/error.log ./incident/
```

The file contains `ERROR` only, redacted with the same field policy as the console.
Recreating the container discards it; point
`SDKWORK_API_CLOUD_GATEWAY_ERROR_LOG_DIR` at a mounted volume for retention.

## 2. Exporting logs (incident attachment)

```bash
bin/docker-deploy.sh logs --environment demo --tail 5000 --export ./incident
# writes incident/gateway-demo-i1-| Environment | Health port |
|---|---|
| development | 3910 |
| test | 3911 |
| staging | 3912 |
| demo | 3914 |
| production | 3913 |-<UTC>.log.gz + .sha256
```

Treat exports as secret-adjacent material.

## 3. Health ports

/readyz

Probe: `bin/doctor.sh --environment demo` checks container health and
`http://127.0.0.1:<port>GATEWAY_POSTGRES_*`.

## 4. Known log signatures

| Signature | Meaning | Action |
|---|---|---|
| `panicked at` | process-level crash | container restarts; capture logs and escalate |
| many `connection refused` (DB/Redis) | dependency unreachable | check `GATEWAY_POSTGRES_*` HOST/PORT/password |
| `not healthy` / healthcheck timeout | slow start or blocked dependency | `doctor.sh` compose + probe checks |
| no output after start | restart loop | `doctor.sh` health check reports the count |

## 5. Log levels

`RUST_LOG` (or the equivalent key) controls the level: `development/test`
default to `debug`, `staging/demo/production` to `info`. Enabling `debug` in
production requires a change record and an expiry.
