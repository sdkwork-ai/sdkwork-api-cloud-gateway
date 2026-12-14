# api.aidaxuesheng.com gateway 0.1.234 deployment (2026-12-14)

Status: DEPLOYED — gateway 0.1.234 healthy on api.aidaxuesheng.com behind
nginx, reusing the sdkwork-specs wildcard certificate (no self-signed cert
in any enabled vhost). 0.1.233 is the rollback target on this host.

## Pull

sdkwork-space pull (parallel, `git pull --ff-only` per submodule, dirty
trees skipped, diverged trees never force-merged): 89 submodules
fast-forwarded to origin/main — incl. gateway `31d07fa -> 97ab0ca`
(CORS OEM-family refactor, react 19.3.1 pinning) and appstore
`86bc7935` — 20 already current, 2 skipped dirty
(sdkwork-birdcoder2, sdkwork-daxuedazi), 3 skipped diverged
(sdkwork-birdcoder2-portal, sdkwork-music, sdkwork-news; local commits
preserved, no reset). Log:
`pull-all-repos-20261214-144436.log` in the sdkwork-space root.

## Fast verification before packaging

With `CARGO_TARGET_DIR=/home/sdkwork/cargo-target`:

- `cargo metadata --locked` OK; `cargo fmt --check` OK.
- `check:standards`, topology, process-shared pool, model-catalog
  assets, CORS carriers (24 canonical), container deployment matrix
  (10 combos), `build:container:check` — all pass.
- `gateway:api:validate` initially failed on exactly one closure gap:
  appstore `86bc7935` added backend
  `GET/PUT /backend/v3/api/applications/{appId}/download_profile`
  outside the configured apiSurfaces. Fixed in this repo by declaring
  the `/backend/v3/api/applications` prefix (`specs/component.spec.json`
  apiSurfaces + dependency apiPrefixes); closure then passes with
  4298 routes. Committed and pushed as `39f5fec` before packaging.
- `cargo test --workspace`: 209 passed, 0 failed.
- Node suites (`node --test` over the 11 script suites): 138/138.

## Packaging (all fresh, current code)

- Version bumped to 0.1.234 in `agent.app.config.json`
  (currentVersion + latest.BETA + release note).
- Built inside the existing bookworm build container
  (`gw-0198-build`, `/cargo-target` bind-mounted to
  `/home/sdkwork/cargo-target`) because the host lacks OpenSSL headers;
  `dist/container-image-build` was deleted first and is re-staged by
  the packager with copies that do not preserve timestamps;
  `docker build --no-cache` (packager-internal).
- `pnpm build:container:install` produced
  `dist/docker-install/sdkwork-api-cloud-gateway-install-0.1.234.bundle`
  (image `registry.sdkwork.com/apps/sdkwork-api-cloud-gateway:0.1.234`,
  image id `sha256:2c59be23…`, bundle sha256 `dbdc5c4b…`).

## Local independent verification

The local development environment (independent from remote production)
was upgraded in place to 0.1.234 via the bundle `release.sh deploy
--environment development --embedded`: healthy after the 175 s gate,
`/healthz` ok, `/readyz` ready.

Note on a discarded smoke attempt: a hand-rolled scratch compose
project reused the fixed external production volume names and failed
PG password auth against the local production database (its
placeholder `<CHANGE_ME>` password). The scratch stack was torn down
immediately (no `-v`, external volumes untouched); local production
PostgreSQL/Redis stayed healthy throughout. Verification proceeded via
the supported bundle deploy path above instead of manual compose.

## Remote deployment (api.aidaxuesheng.com, 43.142.122.230)

Minimal-interruption in-place upgrade; PostgreSQL and Redis containers
were never recreated (6 h uptime retained):

1. Pre-deploy backup (operator rule: Docker install/config only, **no
   database**, keep newest 5): config-only set
   `…/backups/sdkwork-api-cloud-gateway-production-20261214T071502Z`
   (`config.tar.gz` + sha256 + manifest; bundle env/compose/scripts/
   postgres assets, no DB dump, no volumes), then pruned gateway sets
   to the newest 5 (oldest pruned: `…T220745Z`); the pre-change nginx
   snapshot is retained beside them.
2. New bundle copied over `…/bundle` preserving the live
   `env/production.env` (embedded deps, host port 3913,
   `api.aidaxuesheng.com` in `GATEWAY_ALLOWED_HOSTS`); `image.tar.gz`
   transferred as `.new`, sha256-verified, then moved into place.
3. `bash release.sh deploy --environment production --embedded
   --image-tag 0.1.234 --health-timeout 600`: image loaded, deps
   project reused (postgres/redis Running), knowledgebase-rpc and
   gateway i1 recreated, healthy after the 150 s gate.
   `release.sh status`: deployed 0.1.234, instance 1 HEALTHY, drift
   none.
4. Post-deploy config-only backup
   `…production-20261214T071954Z`, pruned to the newest 5 gateway sets.
   Rollback images retained on the host (0.1.233/0.1.230/…).

Public verification: `https://api.aidaxuesheng.com/healthz` →
`{"status":"ok"}`, `/readyz` → ready; CORS preflight from
`https://chat.aidaxuesheng.com` → 200 with echoed origin; apex and
chat sites still 200.

Rollback: `bash release.sh rollback --environment production --to
0.1.233` in the bundle directory (image retained on the host).

## Certificates (sdkwork-specs reuse — no self-signed)

The wildcard certificate generated per sdkwork-specs is reused as-is;
no new certificate was generated and no self-signed pair is used by any
enabled vhost:

| Item | Value |
| --- | --- |
| Specs inventory path | `/etc/sdkwork/certs/aidaxuesheng.com/{fullchain,privkey,cert,chain}.pem` (symlinks to `current/` → `versions/20261214T070619Z-406e753e/`) |
| Source (Let's Encrypt) | `/etc/letsencrypt/live/aidaxuesheng-com-wildcard/` |
| Subject / SANs | `CN=*.aidaxuesheng.com`; `DNS:*.aidaxuesheng.com, DNS:aidaxuesheng.com` |
| Issuer | Let's Encrypt YE2 |
| Validity | 2026-12-14 → 2027-03-14 |

Every `aidaxuesheng.com` vhost already references the specs path:
`api-aidaxuesheng.conf` (this gateway, proxy → `127.0.0.1:3913`),
`aidaxuesheng.com.conf` (apex), `agents-chat-aidaxuesheng.conf`,
`cloudrouter-platform-aidaxuesheng.conf`, `enterprise-admin.conf` —
all with:

```nginx
ssl_certificate     /etc/sdkwork/certs/aidaxuesheng.com/fullchain.pem;
ssl_certificate_key /etc/sdkwork/certs/aidaxuesheng.com/privkey.pem;
```

Verified live with `openssl s_client` for `aidaxuesheng.com`,
`api.`, `chat.`, `admin.`, `platform.` — all present the LE wildcard
above. The former self-signed bootstrap pairs are archived only
(`/etc/sdkwork/certs/_legacy/…`, plus the inactive
`api-aidaxuesheng.conf.bootstrap.bak`) and are not referenced by any
enabled server block. `nginx -t` passes. No manual certificate action
is outstanding for this domain family.

## nginx edge (unchanged by this deployment)

`/etc/nginx/conf.d/api-aidaxuesheng.conf`: `:80` ACME webroot +
reverse proxy, `:443 ssl http2` same proxy to `127.0.0.1:3913`
(WebSocket upgrade, 300 s timeouts, 64 MB body). Activation remains
reload-only; no `default_server` changed.
