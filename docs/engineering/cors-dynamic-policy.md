# Dynamic CORS policy and multi-level sub-domain origins

Status: implemented in `sdkwork-api-cloud-gateway` 0.1.72+ (runtime read path).
Audience: platform operators and the console team wiring the admin UI.

## Symptom

Browsers on `https://mall.sdkwork.com` (and any other first-party sub-domain that
is not in the exact allowlist) received:

```json
{
  "type": "https://docs.sdkwork.com/problems/40301",
  "title": "Permission required",
  "status": 403,
  "detail": "CORS origin is not allowed by API policy",
  "instance": "GET /app/v3/api/catalog/spus",
  "code": 40301,
  "failedStage": "cors",
  "reason": "forbidden"
}
```

Evidence from the production gateway log (`docker logs
sdkwork-api-cloud-gateway-production-i1-gateway-1`):

- `OPTIONS /app/v3/api/catalog/spus` returned `200` **with**
  `access-control-allow-origin: https://mall.sdkwork.com`, because the edge
  `CorsLayer` did honor the sub-domain rule (`SDKWORK_CORS_SUBDOMAIN_BASE_DOMAINS`);
- the follow-up `GET` returned `403` with `failedStage: cors` and no
  `access-control-allow-origin`, which is what the browser surfaces as a CORS
  failure.

## Root cause

The platform edge and the embedded request-path pipeline evaluated **different**
CORS policies.

1. `web_framework.rs::gateway_cors_policy` attached the registered console-host
   pattern but evaluated the sub-domain rule (`SDKWORK_CORS_SUBDOMAIN_BASE_DOMAINS`)
   only inside the edge layer predicate.
2. The embedded framework host builds its pipeline policy in
   `sdkwork-iam-web-adapter::iam_web_security_policy`, which projected **console
   hosts only**. Its Cors stage therefore rejected every origin outside the
   exact `SDKWORK_CORS_ALLOWED_ORIGINS` list.
3. `mall.sdkwork.com` is not an exact origin and not a console label, so the
   pipeline answered `40301`. `platform.birdcoder.com` worked only because it is
   listed exactly.

The same gap made deeper names (`region.console.sdkwork.com`) impossible to
declare inside the ordinary allowlist.

## Second defect uncovered behind the CORS failure

Because the Cors stage runs before route resolution, the `40301` masked a second
production defect. Probing the live gateway with a currently allowed origin
(`Origin: https://platform.birdcoder.com`) shows:

| request | result |
| --- | --- |
| `GET /app/v3/api/catalog/categories` | `200` |
| `GET /app/v3/api/promotions/offers` | `200` |
| `GET /app/v3/api/catalog/products` | `503` (dependency unavailable) |
| `GET /app/v3/api/catalog/spus` | `404 route is not registered in the gateway route manifest` |

The mall storefront (PC/H5/mini program/Flutter) calls
`GET /app/v3/api/catalog/spus` and `/catalog/spus/{spuId}` through
`sdkwork-commerce-app-sdk`, but no T1 domain service published those routes —
`sdkwork-mall/docs/architecture/api/storefront-browse-regression.md` already
records the same finding. The gateway was behaving correctly: the missing
publisher belonged to the catalog/commerce contract, not to this gateway.

### Resolution (storefront moved to the published collection)

The catalog authority retired the `/catalog/spus` collection on purpose — it was a
second name for `commerce_product_spu`, and its contract forbids re-exposing it
(`sdkwork-catalog/docs/product/prd/PRD.md`: no SPU aliases, no duplicate
product/SPU app routes). Publishing the alias here would have added a second
wire name for one read model, so the fix belongs to the callers:

- `sdkwork-catalog` now declares `q` on `products.list`, the free-text filter the
  storefront search box and home rails send (`apis/app-api/catalog/catalog-app-api.openapi.json`,
  handler passes it to `ProductSpuListQuery`); the app SDK was regenerated
  through `pnpm sdk:generate`.
- The mall storefront (PC wiring, H5 home/shop/catalog services, mini program
  and Flutter clients) now calls `GET /app/v3/api/catalog/products` and
  `GET /app/v3/api/catalog/products/{productId}` — routes the catalog manifest
  already carried and the gateway already composed — instead of the retired
  `spus` collection. `sdkwork-mall/docs/architecture/api/storefront-browse-regression.md`
  records the corrected status.

The gateway needed no route change: `products.list` / `products.retrieve` were
already in the composed manifest as `dual-token-or-anonymous`, so the paths now
resolve instead of answering `40401`.

The richer storefront projection the mall UX still wants (primary media, price
range, and SKU summary on the list and detail) is a separate read-model change;
until it ships the storefront renders the product fields and falls back where a
field is absent.

## Fix

- `sdkwork-web-core`:
  - `CorsPolicy` gained `registered_subdomain_hosts`; `allows_origin` now
    consults it, so every caller (edge layer, header writer, pipeline, admin
    validation) shares one answer.
  - New `cors_wildcard` module adds host-wildcard allowlist entries:
    - `https://*.example.com` — exactly one label;
    - `https://**.example.com` — one or more labels (second, third, fourth and
      deeper levels).
    Matching is suffix-anchored on whole DNS labels, scheme-exact, port-free,
    userinfo-free, requires a base domain of at least two labels, and never
    matches the apex.
- `sdkwork-web-bootstrap`: `with_registered_subdomain_hosts_from_env` plus the
  sub-domain vocabulary re-exports.
- `sdkwork-iam-web-adapter::iam_web_security_policy`: projects the sub-domain
  rule into the pipeline policy (fail-closed at startup), exactly like the
  console-host pattern.
- `sdkwork-api-cloud-gateway`:
  - `gateway_cors_policy` attaches the sub-domain rule to the policy;
  - config validation accepts host-wildcard entries in `cors.allowedOrigins`
    (production included);
  - a new `cors_dynamic` module provides the admin-managed overlay.

## Deployment-managed origin families (OEM / customer-managed domains)

An OEM or white-label installation — and any deployment that serves a
customer-managed alias, such as the `api.aidaxuesheng.com` campaign host — runs
browsers on a base domain outside the registered product registry. The console
pattern (`CORS_SPEC.md` §5) and the registered sub-domain rule (§5.1) cannot
express such a domain, and its hosts cannot be enumerated because the family is
operator data.

`CORS_SPEC.md` §5.2 makes the deployment's own declaration the authority:

| Declaration | Supplies |
| --- | --- |
| `etc/sdkwork.deployment.config.json` `environments.<environment>.publicHosts` and `cloudApiBaseUrl` | the public hosts the installation serves for that lifecycle |
| `etc/oem/<key>/oem.json` `brand.primaryDomain`, `environments.<environment>.publicHosts`, `apiBaseUrl`, `deployBaseUrl`, `iamBaseUrl` | the selected OEM customer's domain family (`OEM_DEPLOYMENT_SPEC.md` §3) |

Every base domain of those declared hosts that is outside
`SDKWORK_REGISTERED_SERVICE_BASE_DOMAINS` becomes a deployment-managed family,
materialized as the apex plus the `https://*.<base>` (one label) and
`https://**.<base>` (one or more labels) host wildcards — a host wildcard never
matches the apex, which is why the apex is listed explicitly. Plain-HTTP
counterparts are added outside production only.

The derivation lives in `scripts/cors-allowed-origins.mjs`
(`deploymentManagedBaseDomains`, `canonicalDeploymentManagedOrigins`) and
`scripts/derive-cors-allowed-origins.mjs --apply` writes the result into every
gateway carrier. Both CORS layers evaluate it: the edge policy reads the expanded
origins from `[cors].allowedOrigins`, and the embedded pipeline reads the same
entry list from `SDKWORK_CORS_ALLOWED_ORIGINS` (compose maps the host-side
`GATEWAY_CORS_ALLOWED_ORIGINS` onto it).

### Onboarding another OEM domain

1. Declare the domain as a public host: add `api.<domain>` (and the console
   hosts) to the deployment index `publicHosts`/`cloudApiBaseUrl`, or add the OEM
   binding `etc/oem/<key>/oem.json` with its `brand.primaryDomain`.
2. Run `node scripts/derive-cors-allowed-origins.mjs --apply`; it rewrites the
   TOML `[cors].allowedOrigins` and `docker/env/<environment>.env` carriers.
3. Redeploy. No source change and no new framework constant is involved.

The gates keep the declaration and the carriers in step:
`scripts/validate-docker-deployment.mjs` fails when a declared family is missing
from a carrier, and `pnpm check:cors-standard` refuses a host wildcard whose base
domain the deployment does not declare — so the rule can never widen CORS to an
unrelated third-party domain.

## Admin-managed (backend-configured) CORS

The platform edge reads the existing framework table and hot-swaps its
in-memory policy. No code change, no config edit and no redeploy is needed to
add or remove an origin.

### Storage

`stg_cors_policy` (owned by `sdkwork-settings`, whose backend API is the only
writer), one row per `(tenant_id, environment)`:

| column | meaning |
| --- | --- |
| `tenant_id` | deployment scope, `SDKWORK_CORS_POLICY_TENANT_ID` (default `0`; falls back to `cors.dynamic.tenantId` when unset) |
| `environment` | canonical lifecycle label (`production`/`staging`/`demo`/`test`/`development`); the framework labels `prod`/`test`/`dev` stay read aliases |
| `allow_all_origins` | boolean; ignored in production-like environments |
| `allowed_origins` | JSON array of exact origins and/or host wildcards |
| `allowed_methods` | JSON array merged onto the framework method allowlist |
| `allowed_headers` | JSON array merged onto the credential/protocol header allowlist |
| `expose_headers` | JSON array written as `Access-Control-Expose-Headers` |
| `max_age_seconds` | `Access-Control-Max-Age` (`0..=86400`, `NULL` = framework default) |
| `allow_private_network` | Private Network Access preflight |
| `allow_credentials` | boolean, applied to the pipeline and header writer |
| `version` | change signal; the upsert increments it |

Example:

```json
{
  "allowAllOrigins": false,
  "allowedOrigins": [
    "https://platform.birdcoder.com",
    "https://**.sdkwork.com",
    "https://*.birdcoder.com"
  ],
  "allowCredentials": true
}
```

### Refresh model

- One snapshot (`Arc<CorsPolicySnapshot>`) per process, published atomically;
  the request path performs one read lock plus one `Arc` clone.
- The settings writer publishes `pg_notify('sdkwork_cors_policy_changed',
  version)` from the saving transaction. Every process holds one `LISTEN`
  connection and refreshes on the notification, so a save is enforceable on the
  request that follows it.
- A background scan (default every 10 s, config
  `cors.dynamic.refreshIntervalSeconds`, bounded 2–3600 s) reads the row and
  swaps the snapshot **only** when `version` changes, so the steady state costs
  one indexed point read per interval. It is the convergence fallback when the
  notification channel is unavailable.
- Every process and replica runs its own scan; a fleet restart is jittered by up
  to 25 % of the interval. This is what keeps a multi-process/distributed
  deployment converged without a shared pub/sub channel and without restarts.
- A missing table, a decode error or a database outage keeps the last good
  snapshot (the static floor on first load); CORS never fails open.
- Invalid admin entries (non-HTTP schemes, credentials, paths, `*`, malformed
  wildcards) are logged and skipped.
- `allow_all_origins` from the row is ignored in production-like environments
  with a warning; use explicit origins or host wildcards instead.
- The overlay is handed to the embedded pipeline through
  `DynamicCorsPolicySource`; when the row is empty the source returns `None`, so
  the pipeline keeps its zero-copy static policy reference.

### Observability

- `GET /internal/gateway/diagnostics` now reports a `cors` block
  (`appliedVersion`, `dynamicOriginCount`, `refreshAttempts`, `refreshFailures`,
  `registeredSubdomainHosts`, …).
- `GET /metrics` exposes
  `sdkwork_api_cloud_gateway_cors_policy_refresh_total`,
  `..._refresh_failures_total`, `..._version`, `..._dynamic_origins`.

### Configuration

```toml
[cors.dynamic]
enabled = true
refreshIntervalSeconds = 10
tenantId = "0"
```

Environment overrides: `SDKWORK_CORS_DYNAMIC_ENABLED`,
`SDKWORK_CORS_DYNAMIC_REFRESH_INTERVAL_SECONDS`,
`SDKWORK_CORS_DYNAMIC_TENANT_ID`.

## Operator actions

- Add a first-party sub-domain family without a deploy: edit
  `/admin/settings` → 系统配置 → CORS 跨域设置 (or `PATCH` the settings document
  directly) and the edge applies it within one scan interval.
- Prefer `https://**.sdkwork.com` over enumerating hosts; it covers second,
  third and fourth levels.
- Remove an origin by removing it from `allowedOrigins`; the settings upsert
  bumps `version`, which every process observes on its next scan.

## Admin console surface (`/admin/settings` → 系统配置 → CORS 跨域设置)

The platform edge serves the settings document the console edits:

| method | path | purpose |
| --- | --- | --- |
| `GET` | `/backend/v3/api/system/cors/settings` | read the platform-scoped row (defaults when absent) |
| `PATCH` | `/backend/v3/api/system/cors/settings` | validate and upsert the row, bumping `version` |

- Auth: the composed pipeline authenticates the console's dual token and
  resolves the tenant. The handler then asks `platform_authority`, the single
  administrator definition every gateway-owned console surface shares. A caller
  is admitted when **any** of the following holds:

  1. it authenticated under the configured storage tenant
     (`cors.dynamic.tenantId`) — the deployment's own principal, which is also
     the bootstrap Access-Token subject (`user_id = "system"`) of a packaged
     console;
  2. it is an active `owner` of its own tenant
     (`iam_organization_membership`) — the installation's bootstrap
     administrator signs in this way;
  3. it has an active `admin`/`owner` membership of the organization its
     verified token selected, narrowed to the configured super administrator
     when one is configured;
  4. it holds the `iam:platform:admin` bootstrap operator grant.

  The caller's tenant is never compared to the storage scope: a platform
  administrator signs in under the platform tenant while the row is keyed by a
  deployment storage scope, and that string comparison answered `40301` for
  every legitimate administrator.
- Authorization change is additive and fail-closed: an unauthenticated context
  is never an administrator, a negative answer keeps `40301`, and a directory
  failure answers `50301` instead of degrading.
- Body: `{ "allowAllOrigins": false, "allowedOrigins": ["https://**.sdkwork.com"],
  "allowCredentials": true }`. Entries are validated (HTTP(S) origin or host
  wildcard, no credentials/path/query/`*`), de-duplicated, capped at 512, and
  `allowAllOrigins` is rejected in production-like environments.
- Response: `SdkWorkApiResponse` `{ code: 0, data: { item: { allowAllOrigins,
  allowedOrigins, allowCredentials, version } }, traceId }`; `version` is a
  decimal string per `API_SPEC` §13.
- Console: `sdkwork-cloudrouter-pc` renders the "CORS 跨域设置" panel at the top
  of `/admin/settings` (origin list editor with wildcard hints, credentials
  switch, save/reload, version display).

Mounted only by the embedded runtime that has a PostgreSQL pool; it is part of
the composed pipeline (route manifest contribution), so the console reaches it
through the same authenticated edge as the other `/backend/v3/api/system/*`
settings endpoints.

## Remaining integration notes

- The framework control-plane route set
  (`/backend/v3/api/web-framework/cors_policies`) remains unmounted because its
  `web-framework.*` permissions are not seeded in the platform IAM catalog; the
  dedicated `/system/cors/settings` document above is the operator-facing
  surface instead.
- The live deployment picks up the new routes and console build on the next
  ordinary release. Server-side `env/<environment>.env` files created before
  this change keep their contents (`prepare-envs.sh` never overwrites them), so
  add `GATEWAY_CORS_DYNAMIC_TENANT_ID=100001` there (or re-run with
  `--force`) when deploying to an existing install.
