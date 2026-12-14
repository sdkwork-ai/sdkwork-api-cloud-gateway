# api.aidaxuesheng.com gateway 0.1.235 deployment (2026-12-14)

Status: DEPLOYED — gateway 0.1.235 healthy on api.aidaxuesheng.com behind
nginx; CORS for the OEM `aidaxuesheng.com` family fixed on the live host
(apex and every subdomain origin now echo `Access-Control-Allow-Origin`).
0.1.234 is the rollback target on this host.

## Pull

sdkwork-space pull (`pull-all-repos.sh`, `git pull --ff-only` per submodule,
sequential): 106 pulled, 5 skipped dirty, 3 diverged failed-fast-forward.
Named updates: sdkwork-rtc `61ce136 -> afc02c0`, sdkwork-missory
`a2b77a2 -> 74f9291`, sdkwork-whatseek `adc8e3d -> bacafc8`,
sdkwork-zhiya `69d36fa -> c9fa52f` — all the browser 17-base brand-family
configuration. Skipped dirty (local work preserved, no reset):
sdkwork-agents (submodule pointer `apps` only), sdkwork-specs (local
certificate-tool work), sdkwork-enterprise-admin (local nginx publish-cert
work), sdkwork-birdcoder2 (plugin pointers + lock), sdkwork-daxuedazi
(plugin pointers, 3 behind — frontend only). Skipped diverged:
sdkwork-birdcoder2-portal, sdkwork-music, sdkwork-news. Verified afterwards
with `rev-list --left-right --count HEAD...origin/main` per repository:
every gateway build-input repository is exactly at `origin/main`; only the
three diverged frontends and frontend-only daxuedazi differ.

## Fast verification before packaging

With `CARGO_TARGET_DIR=/home/sdkwork/cargo-target`:

- `cargo metadata --locked` OK; `cargo fmt --check` OK.
- API operation patterns + response envelope OK.
- `check:standards` (source config, app manifest incl. deployment targets,
  agent/workflow, pnpm scripts, repository docs, API assembly closure,
  OpenAPI auth conformance, body-read contract) — pass.
- `gateway:api:validate`: 4298 method/path routes.
- Topology, process-shared pool, model-catalog assets, CORS carriers
  (24, drifted=0), container deployment matrix (10 combos),
  `build:container:check`, `workflow:validate` — pass.
- `cargo test --workspace`: 209 passed, 0 failed.
- Node suites (`node --test` over the 11 script suites): 138/138, plus the
  database-bootstrap standard suite.

## CORS fix (OEM aidaxuesheng.com, CORS_SPEC section 5.2)

Pre-fix live probe from the public edge: preflight returned 200 but only
`https://chat.aidaxuesheng.com` / `http://chat.aidaxuesheng.com` echoed
`Access-Control-Allow-Origin`; the apex and every other subdomain
(`admin.`, `platform.`, arbitrary `foo.`, multi-label `a.b.`) echoed
nothing, so browsers blocked those surfaces.

Root cause: the repository carriers already carry the correct section 5.2
deployment-managed family (apex + one-label + multi-label host wildcards)
in `etc/sdkwork-api-cloud-gateway.production.toml`,
`docker/config/config.toml` and `docker/env/production.env.example`, but
the remote live `env/production.env` still carried the pre-refactor exact
value `http://localhost:3913,http://127.0.0.1:3913,https://chat.aidaxuesheng.com,http://chat.aidaxuesheng.com`,
which overrides the TOML allowlist. `aidaxuesheng.com` must not be added
to the section 5.1 registered sub-domain rule: that rule rejects
non-registered base domains at startup (crash-looped on this host during
the 0.1.233 rollout when tried).

Fix applied before packaging this release, via the supported entrypoint:

```bash
bin/config.sh set --environment production \
  --host ssh://ubuntu@api.aidaxuesheng.com \
  --key GATEWAY_CORS_ALLOWED_ORIGINS \
  --value 'http://localhost:3913,http://127.0.0.1:3913,https://aidaxuesheng.com,https://*.aidaxuesheng.com,https://**.aidaxuesheng.com' \
  --yes
bin/docker-deploy.sh upgrade --environment production \
  --host ssh://ubuntu@api.aidaxuesheng.com --image-tag 0.1.234 --yes
```

(Production is `https` only for this family per section 5.2 / 4.1; the old
exact `http://chat.aidaxuesheng.com` entry is superseded by the wildcard.)
Post-fix and post-0.1.235 verification (identical on both tags):
apex, `chat.`, `admin.`, `platform.`, `foo.`, `a.b.` all echo their exact
origin; `evil-aidaxuesheng.com`, `notaidaxuesheng.com` and
`aidaxuesheng.com.evil.com` stay rejected. The live value is preserved
across bundle upgrades (`env/production.env` is never overwritten by a
bundle sync), and the same canonical value ships in the 0.1.235 bundle
templates, so a fresh install is correct without host-specific edits.
Committed as `c93e70d` (release note).

## Packaging (all fresh, current code)

- Version bumped to 0.1.235 in `agent.app.config.json` (committed
  `e4f118f`, pushed before packaging).
- Skills catalog bundle rebuilt
  (`sdkwork-skills/scripts/skillhub/build-catalog-bundle.mjs`:
  254975 rows, contract 2.2.0).
- Built inside the existing bookworm build container (`gw-0198-build`,
  `/cargo-target` bind-mounted to `/home/sdkwork/cargo-target`) via
  `bin/docker-image.sh build --image-tag 0.1.235`;
  `dist/container-image-build` is wiped and re-staged by the packager with
  copies that do not preserve timestamps; `docker build --no-cache`
  (packager-internal).
- `pnpm build:container:install` produced
  `dist/docker-install/sdkwork-api-cloud-gateway-install-0.1.235.bundle`
  (image `registry.sdkwork.com/apps/sdkwork-api-cloud-gateway:0.1.235`,
  image id `sha256:84577e05…`, image.tar.gz sha256 `22e3ed25…`).

## Local independent verification

The local development environment was upgraded in place to 0.1.235 from
the new bundle (live `env/development.env` preserved): healthy after the
210 s gate, `/healthz` ok, `/readyz` ready. (Development carriers are
loopback-only by derivation, so the OEM family correctly does not echo
there; the family is a production carrier.)

## Remote deployment (api.aidaxuesheng.com, 43.142.122.230)

Minimal-interruption in-place upgrade; PostgreSQL and Redis containers
were never recreated (7 h uptime retained):

1. Pre-deploy backup (operator rule: Docker install/config only, **no
   database**, keep newest 5): config-only set
   `…/backups/sdkwork-api-cloud-gateway-production-20261214T075531Z`
   (`config.tar.gz` + sha256 + manifest only), pruned to the newest 5
   gateway sets. Note: an earlier same-minute attempt with
   `--component config` still produced a full set incl. `database.dump`;
   it was deleted immediately (exact path) and replaced by the
   `--no-db --no-volumes` set above — no retained backup on this host
   contains a database dump from this deployment.
2. New bundle copied over `…/bundle` preserving the live
   `env/production.env` (embedded deps, host port 3913,
   `api.aidaxuesheng.com` in `GATEWAY_ALLOWED_HOSTS`, canonical CORS
   family); `image.tar.gz` transferred as `.new`, sha256-verified
   (`22e3ed25…`), then moved into place.
3. `bash release.sh deploy --environment production --embedded
   --image-tag 0.1.235 --health-timeout 600`: image loaded, deps project
   reused (postgres/redis Running), knowledgebase-rpc and gateway i1
   recreated, healthy after the 150 s gate.
4. Post-deploy config-only backup
   `…production-20261214T080012Z`, pruned to the newest 5 gateway sets
   (the pre-change nginx snapshot beside them is retained). Rollback
   image 0.1.234 retained on the host.

Public verification: `https://api.aidaxuesheng.com/healthz` →
`{"status":"ok"}`, `/readyz` → ready; CORS matrix above; apex and chat
sites still 200. `bin/docker-deploy.sh status`: gateway + knowledgebase-rpc
on 0.1.235 healthy, postgres/redis untouched.
`bin/doctor.sh`: 7 passed, 1 warned (the single matched log line is the
`errors=0` field of an INFO compensation line — no real ERROR in the
current tail), 1 failed on the intentional embedded-mode CA-mount
deviation (identical on the long-lived production hosts).

Rollback: `bash release.sh rollback --environment production --to
0.1.234` in the bundle directory (image retained on the host).

## Certificates (sdkwork-specs reuse — no self-signed, nothing outstanding)

Wildcard-first per the specs inventory; already issued and live, no new
certificate was generated by this deployment:

| Item | Value |
| --- | --- |
| Specs inventory path | `/etc/sdkwork/certs/aidaxuesheng.com/{fullchain,privkey,cert,chain}.pem` (`current/` → `versions/20261214T070619Z-406e753e/`) |
| Source (Let's Encrypt) | `/etc/letsencrypt/live/aidaxuesheng-com-wildcard/` |
| Subject / SANs | `CN=*.aidaxuesheng.com`; `DNS:*.aidaxuesheng.com, DNS:aidaxuesheng.com` |
| Issuer / validity | Let's Encrypt YE2, 2026-12-14 → 2027-03-14 (89 days at deploy) |

Verified live with `openssl s_client` for `aidaxuesheng.com`, `api.`,
`chat.`, `admin.`, `platform.`, `foo.` — all present the LE wildcard
above. `certbot certificates` shows 5 valid lineages on the host
(wildcard, apex, api, enterprise-admin, platform), auto-renewal via the
certbot timer. No manual certificate action is outstanding for this
domain family. If the wildcard ever needs re-issuance, it is DNS-01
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

`/etc/nginx/conf.d/api-aidaxuesheng.conf`: `:80` ACME webroot + reverse
proxy, `:443 ssl http2` same proxy to `127.0.0.1:3913` (WebSocket upgrade,
300 s timeouts, 64 MB body). Activation remains reload-only; no
`default_server` changed. The live block in full:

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
