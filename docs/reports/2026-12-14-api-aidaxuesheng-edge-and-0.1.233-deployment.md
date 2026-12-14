# api.aidaxuesheng.com edge + gateway 0.1.230 deployment (2026-12-14)

Status: DEPLOYED — gateway 0.1.233 healthy on api.aidaxuesheng.com (verified from the public edge); incident sequence 0.1.227–0.1.232 retired at their respective gates.

## Scope

First production deployment of `sdkwork-api-cloud-gateway` onto
`api.aidaxuesheng.com` (43.142.122.230, `VM-0-4-ubuntu`), plus the
fresh-install defects this deployment exposed and fixed forward in their
owning repositories. The existing production hosts (api.birdcoder.com /
api.sdkwork.com family on 49.233.93.219, running 0.1.226) are untouched;
0.1.226 remains their rollback target.

## What was wrong before

- The host had no Docker, no PostgreSQL/Redis, and no gateway bundle:
  nginx served only the apex site (`aidaxuesheng.com`) and the agents
  static edge (`chat.aidaxuesheng.com`). `api.aidaxuesheng.com` answered
  with the apex certificate (name mismatch) and no usable backend.
- Two fresh-install-only defects, invisible on every long-lived database
  (their baselines/seeds were applied long ago and recorded):
  1. `sdkwork-rtc` consolidated baseline: the folded migration-0003
     section re-added `ck_rtc_provider_*_environment` CHECKs
     unconditionally although the CREATE TABLE definitions already carry
     them inline. Every empty database aborted provisioning with
     `constraint "ck_rtc_provider_account_environment" ... already exists`.
  2. `sdkwork-iam` role-catalog seed: `ON CONFLICT (tenant_id, code)` did
     not match the org-scoped unique index
     `uk_iam_role_tenant_org_code (tenant_id, organization_id, code)`, so
     fresh installs failed in the seed phase with
     `no unique or exclusion constraint matching the ON CONFLICT specification`.

## Fixes (landed in owning repositories before packaging)

- `sdkwork-rtc` `bc41dd8` — folded 0003 CHECK adds in
  `database/ddl/baseline/postgres/0001_rtc_baseline.sql` are now
  idempotent DO-block guards mirroring the repair block above them. The
  standalone 0003 migration file is unchanged (applied-migration
  checksums are boot-gated by the lifecycle; fresh installs never replay
  it). Live-PostgreSQL regression: original baseline reproduces the exact
  production error on an empty database; fixed baseline applies cleanly
  with all three constraints present exactly once.
- `sdkwork-iam` `789555c2` — `004_iam_role_catalog_seed.sql` conflict
  target aligned to `(tenant_id, organization_id, code)`
  (`organization_id` defaults to `'0'` for tenant-wide catalog roles).
  Seed identity is content-checksummed, so existing databases re-run this
  seed idempotently on upgrade (verified on the local development stack).
  `b30cde0c` — folded-block ledger pin updated for 0074/0075.
- `sdkwork-iam` `d021fd0e`/`f31ea8c8` — migrations 0058/0060/0061/0062/
  0063/0066/0067/0069/0070/0071/0072 folded into the consolidated baseline
  (0070 contributes only its tenant/org index; 0057 was already reflected
  inline). Baseline coverage had recorded them as applied without executing
  them, so fresh installs lacked e.g. the three enterprise-certification
  tables; the folded 0063 CREATEs declare `organization_id NOT NULL
  DEFAULT '0'` per DB089. Verified: folded baseline applies cleanly on an
  empty database.
- `sdkwork-plugins` `cf16e55` — the DSH market catalog seed's retirement
  UPDATE anti-joined every plugin row against the unindexed 13k-row JSONB
  temp payload (13k × 13k extractions, tens of minutes). An expression
  index on `(item ->> 'catalogUrl')` after the payload load makes it probe
  per row; the seed completes in ~20 s on an empty database.
- `sdkwork-cloudrouter` `58093fe2d` — migrations 0015–0071 folded into the
  generated baseline with bootstrap-idempotency guards (guarded
  `ADD COLUMN IF NOT EXISTS`, drop-before-re-add for baseline-declared
  constraints, generated-name drops for the attribution CHECKs, 0072
  index-only section). The stale snapshot was missing five columns
  (incl. both `default_base_url`), three CHECK updates, the
  default-per-modality unique index, and the 0065–0070 read indexes.
  Verified: `tests.test_baseline_bootstrap_idempotency` passes (it failed
  on the pre-fix baseline), and the folded baseline's catalog converges
  with baseline+migration-chain on an empty database.
- `sdkwork-cloudrouter` `e49e7a409` — the retired MCP registry tables
  (0041/0042) excluded from the fold: 0041 created the sdkwork-mcp-owned
  `ai_mcp_server`/`ai_mcp_tool` (divergent retired shapes), which tripped
  the mcp baseline anchor (`ai_mcp_server`) and silently replaced the mcp
  baseline on fresh installs.

## Verification before packaging 0.1.230

(Actual runs this session; see the 0.1.233 release note in `agent.app.config.json`.)

- sdkwork-space pull: 105 siblings at `origin/main`, 0 updated on the
  final pass; 6 dirty skipped (lockfiles/plugin pointers only, incl.
  agents/cloudrouter at origin), 3 font-end repos diverged 1/1
  (birdcoder2-portal/music/news, not gateway build inputs).
- Schema/contract gates: `check:standards`, topology, process-shared
  pool, model-catalog assets, CORS carriers, gateway API closure
  (4295 routes), API operation patterns, response envelope — all pass.
- `cargo metadata --locked`, `cargo fmt --check` pass;
  `cargo test --workspace` 209 passed / 0 failed; Node suites 135/135.
- Image built inside the bookworm build container (host lacks
  `libssl-dev`/autotools headers for `openssl-sys`/`audiopus-sys`):
  fresh staging `dist/container-image-build` wiped by the packager,
  copies without preserved timestamps, `docker build --no-cache`,
  `CARGO_TARGET_DIR=/home/sdkwork/cargo-target`.
- Local development environment upgraded to 0.1.233 and healthy
  (`/healthz` ok, 225 s gate; the changed plugins seed re-ran idempotently).
- A from-empty independent-compose fresh-boot smoke (scratch project,
  production profile, fresh volumes, host port 3999) reached healthy with
  restarts=0 and no manual database patches — the exact path the remote
  production install then took (260 s gate). This smoke is what caught the
  0.1.231 (iam/cloudrouter baseline gaps) and 0.1.232 (MCP anchor
  collision) defects before they could reach the remote host.

## Remote deployment (api.aidaxuesheng.com)

1. Docker Engine 29.1.3 + Compose 2.40.3 installed (`docker.io`,
   `docker-compose-v2` from the Tencent mirror), service enabled,
   `ubuntu` added to the `docker` group. Registry mirror
   `https://mirror.ccs.tencentyun.com` configured (Docker Hub direct is
   unreachable from this host; `pgvector/pgvector:pg18` and
   `redis:8-alpine` pull through it).
2. Backup (operator rule: docker install bundle only, no database,
   keep newest 5): pre-change nginx snapshot at
   `/opt/deploy/sdkwork-api-cloud-gateway/backups/nginx-pre-20261213T194623Z`;
   `bin/backup.sh` pre-change set
   `sdkwork-api-cloud-gateway-production-20261213T202945Z` (config-only in
   effect: the database dump cannot run before the first boot, and the
   dump helper's env sourcing trips on the template `:<VERSION>` token —
   the set stays usable for configuration, per OPERATIONS_SPEC §5).
   Retention `SDKWORK_BACKUP_KEEP=5` applies to canonical sets.
3. Production bundle installed with embedded dependencies
   (`GATEWAY_DEPS_MODE=embedded`, host port 3913 — never published
   publicly; traffic enters through nginx below). Generated
   `production.env` placeholders filled with fresh random secrets on the
   host (PostgreSQL password, memory cursor signing key, CloudRouter
   pepper/key-ring/secrets; outbox URL mirrors the proven local
   production value). `GATEWAY_POSTGRES_CA_FILE_MOUNT` commented out to
   mirror the proven local embedded production (merged trust bundle from
   the embedded PostgreSQL TLS volume).
4. The half-initialized PostgreSQL volume from the failed first boots
   (gateway never listened, no traffic ever served) was removed by exact
   name (`sdkwork-api-cloud-gateway-production-postgres-data`) after
   removing its container, then reinstalled fresh. No rollback target
   exists on this host yet; the first healthy bundle becomes it.
5. Install sequence (each gate failure fixed forward in its owning repository, tags 0.1.227–0.1.232 retired in turn): 0.1.228 reached the rtc baseline defect; 0.1.229 (rtc fix) reached the iam seed defect; 0.1.230 (iam seed fix) stalled in the plugins DSH retirement anti-join (76 MB seed, statement without index — the `SET LOCAL statement_timeout = '30min'` guard made it a slow success, not a hang); 0.1.231 (plugins fix) was caught by a local fresh-boot smoke exposing the iam drift and cloudrouter stale-baseline gaps; 0.1.232 (iam+cloudrouter folds) was caught by the same smoke exposing the MCP anchor collision (cloudrouter's folded 0041 created the mcp-owned `ai_mcp_server`, tripping the mcp baseline anchor). 0.1.233 passed the local fresh-boot smoke (independent compose project, empty volumes, production profile, no manual database patches: healthy, restarts=0), the local development upgrade (healthy, 225 s), and the remote production install (healthy, 260 s gate, restarts=0). The half-initialized database volumes from the failed attempts were removed by exact name before the final install (the gateway had never listened, so no served data existed to lose); the final install ran on a fresh volume.
6. Host-specific live configuration (applied via `bin/config.sh set` on the remote bundle env, then applied with a same-tag upgrade so the container is recreated — `compose restart` does not re-read env): `api.aidaxuesheng.com` added to `GATEWAY_ALLOWED_HOSTS` (the campaign host is registry-only by design in `scripts/deployment-contract.test.mjs`; docker templates keep the 16-host family), and `https://chat.aidaxuesheng.com` + `http://chat.aidaxuesheng.com` added to `GATEWAY_CORS_ALLOWED_ORIGINS`. Adding `aidaxuesheng.com` to `GATEWAY_CORS_SUBDOMAIN_BASE_DOMAINS` was tried and reverted within the same maintenance window: gateway config validation rejects base domains outside the registered service families (`cors.registeredSubdomainHosts`), which crash-looped the instance until the value was restored; the exact-origin entries are the supported mechanism. Public verification after the final recreate: `https://api.aidaxuesheng.com/healthz` → `{"status":"ok"}`, `/readyz` → ready, plain HTTP also OK, CORS preflight from `https://chat.aidaxuesheng.com` returns 200 with `access-control-allow-origin: https://chat.aidaxuesheng.com`, apex (`aidaxuesheng.com`) and chat (`chat.aidaxuesheng.com`) still 200.
7. `bin/doctor.sh --environment production --host ssh://ubuntu@api.aidaxuesheng.com`: 7 passed, 1 warned (historical crash-loop log lines from the failed attempts; no ERROR lines in the current tail), 1 failed — `config` drift on `GATEWAY_POSTGRES_CA_FILE_MOUNT` missing vs the example template. That deviation is intentional and identical on the long-lived production hosts: embedded mode uses the merged trust bundle from the postgres-tls volume, and the mount source file (a host PostgreSQL CA) does not exist on this host by design.
8. Backups after the healthy install: `SDKWORK_BACKUP_KEEP=5 bin/backup.sh create --no-db --no-volumes` produced config-only set `sdkwork-api-cloud-gateway-production-20261214T011652Z` (sha256 `bbeee1a905b4…`) and pruned the canonical sets to exactly the newest 5. The pre-change nginx snapshot (`nginx-pre-20261213T194623Z`) is retained beside them. No database backup exists on this host by operator rule; the embedded PostgreSQL volume is the only database state and is recreated deterministically by a fresh install (seeds are idempotent and content-checksummed).

## nginx edge (additive, existing sites untouched)

`/etc/nginx/conf.d/api-aidaxuesheng.conf` (snapshot of the pre-change
`conf.d`/`sites-enabled` kept beside the backups above):

- `:80` `api.aidaxuesheng.com`: ACME webroot location plus reverse proxy
  to `127.0.0.1:3913` (WebSocket upgrade headers, 300 s timeouts,
  64 MB body).
- `:443` `api.aidaxuesheng.com`: same proxy with
  `ssl_certificate /etc/letsencrypt/live/api.aidaxuesheng.com/fullchain.pem`.
- Reload-only activation (`nginx -t` + `systemctl reload nginx`); the
  apex and `chat.aidaxuesheng.com` vhosts were not modified, and no
  `default_server` changed. Expected answers before first boot: 502 from
  this vhost only.

## Certificates

Inventory at deployment time (publisher = Let's Encrypt unless noted):

| Name | Cert | Expiry / status |
| --- | --- | --- |
| `aidaxuesheng.com` | LE ECDSA, exact name | 2027-03-09, valid |
| `api.aidaxuesheng.com` | **new LE ECDSA (this deployment, HTTP-01 webroot)** | 2027-03-13, valid; auto-renewal via certbot timer + deploy hook reload |
| `chat.aidaxuesheng.com` | self-signed SDKWork pair (SAN `*.aidaxuesheng.com`) at `/etc/sdkwork/certs/agents-chat-aidaxuesheng/` | bootstrap only; replace with the wildcard below |
| `api.sdkwork.com`, `api.birdcoder.com` | LE exact-name pairs | valid to 2027-01-30 |
| `api.noaper.com` | LE wildcard `*.noaper.com` | valid to 2027-01-25 |
| `api.dtupay.com`, `api.dtupay.cn`, `api.noaper.cn`, `api.sdkwork.cn`, `api.birdcoder.cn`, `api.skubc.com/.cn`, `api.zowalk.cn`, `api.offer86.com/.cn`, `api.86offer.com/.cn` | no answering certificate on 443 today (several have no A record) | pre-existing, on the 49.233.93.219 edge — see manual commands below |
| `api.zowalk.com` | LE cert for `caiwu.cqmiao.com` (name mismatch) | pre-existing |

The requested default — one wildcard per registrable domain — needs a
DNS-01 issuance, which cannot run unattended here (no DNS provider
credentials on the host). Manual copy-paste configuration:

```bash
# On api.aidaxuesheng.com (43.142.122.230), for the *.aidaxuesheng.com wildcard.
# DNS-01 with manual TXT (repeat --manual-auth-hook for a scripted DNSPod hook
# once a DNSPod API token is provisioned):
sudo certbot certonly --manual --preferred-challenges dns \
  -d aidaxuesheng.com -d '*.aidaxuesheng.com' \
  --manual-auth-hook 'echo "publish the printed _acme-challenge TXT at your DNS provider, then press Enter"' \
  --deploy-hook 'systemctl reload nginx'
# Publish it at the registrar/DNSPod zone aidaxuesheng.com:
#   _acme-challenge.aidaxuesheng.com  TXT  <value printed by certbot>
# After issuance, point every *.aidaxuesheng.com vhost at:
#   ssl_certificate     /etc/letsencrypt/live/aidaxuesheng.com/fullchain.pem;
#   ssl_certificate_key /etc/letsencrypt/live/aidaxuesheng.com/privkey.pem;
# and keep the HTTP-01 exact-name certs as fallback during the switch.
```

For the 49.233.93.219 edge families without certificates, run the same
shape per registrable domain on that host (HTTP-01 works for exact names
whose DNS already resolves there):

```bash
sudo certbot certonly --webroot -w /var/www/html \
  -d api.sdkwork.cn -d api.birdcoder.cn --non-interactive --agree-tos
sudo certbot certonly --webroot -w /var/www/html \
  -d api.dtupay.com -d api.86offer.com -d api.offer86.com --non-interactive --agree-tos
# Wildcards (DNS-01, manual TXT) per registrable domain, e.g.:
sudo certbot certonly --manual --preferred-challenges dns \
  -d '*.sdkwork.cn' --deploy-hook 'systemctl reload nginx'
```

## Rollback

- This host: `bin/docker-deploy.sh rollback --environment production --yes --host ssh://ubuntu@api.aidaxuesheng.com`
  (bundle-owned release ledger; 0.1.233 is the first healthy release on
  this host, so a rollback here means `down`, removing the api vhost, and
  restoring the nginx snapshot above — there is no earlier healthy image
  on this host to roll back to. The config-only backup sets and the
  bundle's embedded PostgreSQL volume remain for forensics/reinstall.)
- Existing production hosts: unchanged, still on 0.1.226 (rollback target
  for the 0.1.23x line once it is upgraded there).
