# api.aidaxuesheng.com gateway 0.1.236 deployment (2026-12-15)

Status: DEPLOYED — gateway 0.1.236 healthy on api.aidaxuesheng.com behind
nginx; the `aidaxuesheng.com` CORS family now passes every specs gate
(`check:cors-standard` 0 issues) and echoes apex plus every sub-domain.
0.1.235 is the rollback target on this host.

## Pull

sdkwork-space pull (`pull-all-repos.sh`, `git pull --ff-only` per repository):
110 pulled, 0 updated, 2 skipped dirty, 2 diverged failed-fast-forward.
Skipped dirty (local work preserved, frontend plugin pointers + lock only):
sdkwork-birdcoder2 (129 behind), sdkwork-daxuedazi (151 behind). Skipped
diverged: sdkwork-birdcoder2-portal (ahead 4 / behind 1), sdkwork-music
(ahead 1 / behind 6). None are gateway build inputs; verified per repository
with `rev-list --left-right --count HEAD...origin/main` — the gateway and
every Rust/Cargo build-input sibling sit exactly at `origin/main`.

## Fast verification before packaging

With `CARGO_TARGET_DIR=/home/sdkwork/cargo-target` (host path; the
`/home/<OEM-domain>/cargo-target` literal is not creatable by the operator
account — `/home` is root-owned — so the operator home that owns the build
container bind mount is used, as in every release since 0.1.226):

- `cargo metadata --locked` was the first failure together with
  `check:cors-standard` (below); both fixed forward before packaging, no
  full build was attempted first.
- `cargo fmt --check`, API operation patterns + response envelope — pass.
- `check:standards`, gateway API closure (4301 routes, up from 4298),
  topology, process-shared pool, model-catalog assets, CORS carriers (24),
  container deployment matrix (10 combos), `build:container:check`,
  `workflow:validate` — pass.
- `cargo test --workspace`: 209 passed, 0 failed; sdkwork-web-core:
  264 passed; Node suites 138/138.

## CORS registry alignment (the root-cause fix)

Pre-fix gate evidence: `pnpm check:cors-standard` failed on
`etc/topology/cloud.production.env`, `etc/topology/standalone.production.env`
and `docker/env/production.env.example` — the `https://*.aidaxuesheng.com` /
`https://**.aidaxuesheng.com` host wildcards shipped in 0.1.235 are "not a
declared deployment-managed base domain". Root cause: three registries
disagreed. specs `tools/webserver/host-registry.mjs` gained
`aidaxuesheng.com` on 2026-12-14 (d5f60eb), so the specs CORS scanner treats
it as registered and excludes it from the section 5.2 deployment-managed
families; the Rust runtime registry (`SDKWORK_REGISTERED_SERVICE_BASE_DOMAINS`)
and the gateway mirrors still held the 16-base family without it, which is
why section 5.2 wildcards were the only mechanism that worked at runtime.

Fix, landed in each owning repository before packaging:

- sdkwork-specs `1eb99f6`: add the `aidaxuesheng.com` partner row to
  APP_RUNTIME_TOPOLOGY_NAMING section 9.3 (the normative table now matches
  the JS registry).
- sdkwork-web-framework `7650ce6`: add `aidaxuesheng.com` to
  `SDKWORK_REGISTERED_SERVICE_BASE_DOMAINS` (17 bases), so the section 5.1
  validator accepts it at startup instead of rejecting the policy.
- sdkwork-api-cloud-gateway `a66976b`: mirror the 17-base registry in
  `BASE_DOMAINS`, trust the apex plus every sub-domain through
  `SUBDOMAIN_TRUSTED_BASE_DOMAINS` (section 5.1; `matches()` covers the apex
  and any depth), drop the wildcard family from the exact allow-lists via
  `derive-cors-allowed-origins.mjs --apply`, expand `platform.api-gateway`
  host families and the deployment index to `api[-suffix].aidaxuesheng.com`
  in every environment, add the hosts to `GATEWAY_ALLOWED_HOSTS` examples,
  carry `SDKWORK_CORS_SUBDOMAIN_*` in the production topology fragment
  (regenerated topology envs), regenerate `Cargo.lock` for the container
  feature set (+`sdkwork-utils-rust` edges from appstore manifests), and
  update the Rust/Node contract tests (16 → 17).

Live-config lesson repeated from 0.1.235: the preserved live
`env/production.env` overrides the bundle templates, so the remote keys were
set through the supported entrypoint before the upgrade (each set keeps a
timestamped `.bak` copy; the module validator warns only on the unresolved
`GATEWAY_IMAGE` placeholder that `prepare-envs.sh` resolves at deploy):

```bash
bin/config.sh set --environment production \
  --host ssh://ubuntu@api.aidaxuesheng.com \
  --key GATEWAY_CORS_ALLOWED_ORIGINS \
  --value 'http://localhost:3913,http://127.0.0.1:3913' --yes
bin/config.sh set --environment production \
  --host ssh://ubuntu@api.aidaxuesheng.com \
  --key GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS \
  --value 'sdkwork.com,aidaxuesheng.com,birdcoder.com,sdkwork.cn,birdcoder.cn' --yes
```

Post-fix matrix (local development and the public production edge, identical):
apex, `chat.`, `admin.`, `platform.`, `foo.`, `a.b.` echo their exact origin;
`evil-aidaxuesheng.com`, `notaidaxuesheng.com` and
`aidaxuesheng.com.evil.com` stay rejected.

## Packaging (all fresh, current code)

- Version bumped to 0.1.236 in `agent.app.config.json` (committed `9c6cc7c`,
  pushed before packaging).
- Skills catalog bundle rebuilt (`sdkwork-skills`:
  sha256 `fa02d3ef…`, 108,697,912 compressed bytes).
- Built inside the existing bookworm build container (`gw-0198-build`,
  `/cargo-target` bind-mounted to `/home/sdkwork/cargo-target`) via
  `bin/docker-image.sh build --image-tag 0.1.236`;
  `dist/container-image-build` is wiped and re-staged by the packager with
  copies that do not preserve timestamps; `docker build --no-cache`
  (packager-internal).
- `pnpm build:container:install` produced
  `dist/docker-install/sdkwork-api-cloud-gateway-install-0.1.236.bundle`
  (image `registry.sdkwork.com/apps/sdkwork-api-cloud-gateway:0.1.236`,
  image id `sha256:e6947945…`, image.tar.gz sha256 `8abadc00…`).

## Local independent verification

The local development environment was upgraded in place to 0.1.236 from the
new bundle (`--deps embedded`; a first external-mode attempt failed its
PostgreSQL preflight without touching the running stack, and the stack stayed
healthy on 0.1.235 throughout). After aligning the preserved live
`GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS` through `bin/config.sh` and upgrading
again: healthy after the 165 s gate, `/healthz` ok, `/readyz` ready, CORS
matrix above (apex/one-label/multi-label echo, lookalikes rejected).

## Remote deployment (api.aidaxuesheng.com, 43.142.122.230)

Minimal-interruption in-place upgrade; PostgreSQL and Redis containers were
never recreated (20 h uptime retained at verification):

1. Pre-deploy backup (operator rule: Docker install/config only, **no
   database**, keep newest 5): `bin/backup.sh create --no-db --no-volumes`
   → `…/backups/sdkwork-api-cloud-gateway-production-20261214T201804Z`
   (`config.tar.gz` only).
2. CORS live keys set via `bin/config.sh` (above), before the restart that
   applies them.
3. Bundle synced over `…/bundle` excluding `env/` (live configuration,
   including the keys just set, preserved); `image.tar.gz` transferred as
   `.new`, sha256-verified (`8abadc00…`), then moved into place. The generic
   `bin/docker-deploy.sh upgrade` path was not used for the sync: it tar-pushes
   the bundle including `env/` (would overwrite the live configuration) and
   its remote-image probe false-positived on this workstation (the 0.1.236
   image exists only locally). The bundle-owned executor is the same code the
   entrypoint delegates to.
4. `bash release.sh deploy --environment production --embedded
   --image-tag 0.1.236 --health-timeout 600`: image loaded, deps project
   reused (postgres/redis Running), knowledgebase-rpc and gateway i1
   recreated, healthy after the 155 s gate.
5. Post-deploy backup `…production-20261214T202344Z` (config-only); the
   backup tool pruned the oldest set itself and the next two oldest were
   removed by exact path, leaving the newest 5 gateway sets plus the
   pre-change nginx snapshot. Rollback image 0.1.235 retained on the host.

Public verification: `https://api.aidaxuesheng.com/healthz` →
`{"status":"ok"}`, `/readyz` → ready; CORS matrix above; apex and chat sites
still 200. `bin/doctor.sh`: 7 passed, 1 warned (single INFO compensation line
matching `errors=0`), 1 failed on the intentional embedded-mode CA-mount
deviation — identical profile to the long-lived production hosts in 0.1.235.

Rollback (image retained on the host): first restore the pre-0.1.236 live
keys — the 0.1.235 runtime registry does not contain `aidaxuesheng.com`, so
its startup validator rejects the 5-base sub-domain list — then roll back:

```bash
bin/config.sh set --environment production \
  --host ssh://ubuntu@api.aidaxuesheng.com \
  --key GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS \
  --value 'sdkwork.com,birdcoder.com,sdkwork.cn,birdcoder.cn' --yes
bin/config.sh set --environment production \
  --host ssh://ubuntu@api.aidaxuesheng.com \
  --key GATEWAY_CORS_ALLOWED_ORIGINS \
  --value 'http://localhost:3913,http://127.0.0.1:3913,https://aidaxuesheng.com,https://*.aidaxuesheng.com,https://**.aidaxuesheng.com' --yes
bash release.sh rollback --environment production --to 0.1.235   # in the bundle directory
```

## Certificates (sdkwork-specs reuse — no self-signed, nothing outstanding)

Wildcard-first per the specs inventory; already issued and live, no new
certificate was generated by this deployment:

| Item | Value |
| --- | --- |
| Specs inventory path | `/etc/sdkwork/certs/aidaxuesheng.com/{fullchain,privkey,cert,chain}.pem` |
| Source (Let's Encrypt) | `/etc/letsencrypt/live/aidaxuesheng-com-wildcard/` |
| Subject / SANs | `CN=*.aidaxuesheng.com`; `DNS:*.aidaxuesheng.com, DNS:aidaxuesheng.com` |
| Issuer / validity | Let's Encrypt YE2, 2026-12-14 → 2027-03-14 (89 days at deploy) |

`certbot certificates` shows 5 valid lineages on the host (wildcard, apex,
api, enterprise-admin, platform), auto-renewal via the certbot timer. SNI for
`foo.aidaxuesheng.com` verified to present the wildcard. No manual certificate
action is outstanding. If the wildcard ever needs re-issuance, it is DNS-01
(registrar zone `aidaxuesheng.com`):

```bash
sudo certbot certonly --manual --preferred-challenges dns \
  -d aidaxuesheng.com -d '*.aidaxuesheng.com' \
  --agree-tos -m <notice-email>
# Publish the printed TXT record at _acme-challenge.aidaxuesheng.com,
# then publish the lineage into the specs inventory and reload nginx:
#   /etc/letsencrypt/live/aidaxuesheng-com-wildcard/{fullchain,privkey}.pem
#   -> /etc/sdkwork/certs/aidaxuesheng.com/{fullchain,privkey}.pem
sudo nginx -t && sudo nginx -s reload
```

## nginx edge (unchanged by this deployment; copy-paste reference)

/etc/nginx/conf.d/api-aidaxuesheng.conf (verified live, `nginx -t` ok):
`:80` ACME webroot + reverse proxy, `:443 ssl http2` same proxy to
`127.0.0.1:3913` (WebSocket upgrade, 300 s timeouts, 64 MB body). Activation
remains reload-only; no `default_server` changed.

```nginx
server {
    listen 80;
    listen [::]:80;
    server_name api.aidaxuesheng.com;

    location ^~ /.well-known/acme-challenge/ {
        root /var/www/html;
        default_type text/plain;
        access_log off;
    }

    access_log /var/log/nginx/api-aidaxuesheng.access.log;
    error_log /var/log/nginx/api-aidaxuesheng.error.log;
    client_max_body_size 64m;

    location / {
        proxy_pass http://127.0.0.1:3913;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_connect_timeout 10s;
        proxy_send_timeout 300s;
        proxy_read_timeout 300s;
    }
}

server {
    listen 443 ssl http2;
    listen [::]:443 ssl http2;
    server_name api.aidaxuesheng.com;

    ssl_certificate     /etc/sdkwork/certs/aidaxuesheng.com/fullchain.pem;
    ssl_certificate_key /etc/sdkwork/certs/aidaxuesheng.com/privkey.pem;
    ssl_trusted_certificate /etc/sdkwork/certs/aidaxuesheng.com/chain.pem;
    ssl_session_timeout 1d;
    ssl_session_cache shared:API_AIDAXUE_SSL:10m;
    ssl_session_tickets off;
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_prefer_server_ciphers off;

    access_log /var/log/nginx/api-aidaxuesheng.access.log;
    error_log /var/log/nginx/api-aidaxuesheng.error.log;
    client_max_body_size 64m;

    location ^~ /.well-known/acme-challenge/ {
        root /var/www/html;
        default_type text/plain;
        access_log off;
    }

    location / {
        proxy_pass http://127.0.0.1:3913;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_connect_timeout 10s;
        proxy_send_timeout 300s;
        proxy_read_timeout 300s;
    }
}
```
