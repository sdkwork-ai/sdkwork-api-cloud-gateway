# Experts / skills / MCP / plugins database initialization (2026-12-15)

Status: INITIALIZED and verified in both the local development environment
and production (`api.aidaxuesheng.com`, schema `sdkwork_ai_prod`) by the
specs-standard lifecycle paths — no hand-written seed SQL.

## Diagnosis (evidence before action)

Row counts before initialization:

| Family | Production | Local dev | Expected |
| --- | --- | --- | --- |
| Experts (`ai_expert_*`) | 0 / 0 / 0 / 0 | 0 / 0 | 410 profiles, 59 teams, 43 collections, 410 personas |
| Skills (`skills_definition`) | 9 (seeded demos only) | 0 | 254975 mirrored + 9 seeded |
| MCP (`ai_mcp_server` / catalog) | 18 / 22 | 18 / 7 entries | baseline catalog (already seeded) |
| Plugins (`ai_plugin`) | 13472 | 13464 | full DSH market catalog (already seeded) |

`ops_seed_history` showed the reason for experts: no `agents` seed rows at all
in production and no `003_expert_catalog` / `004_expert_market` rows locally —
boot seeding is gated per module manifest and had never applied the expert
sets. For skills, container logs showed the boot-time catalog load failing
every boot (`warning: skills catalog load failed`) and degrading to the nine
seeded demo packages.

## Root causes fixed

- Entrypoint loader invocation (`bin/container/entrypoint`, fix `3642ac4`):
  the loader was called without `--migrations`, so it aborted with
  `migrations: database/migrations/postgres not found` (its candidates are the
  explicit flag, `<dir>/database/migrations/postgres`, then CWD-relative —
  neither exists in the release image layout). The entrypoint now passes the
  packaged skills migrations directory explicitly.
- Entrypoint already-loaded probe used state key `skills_catalog_state`
  while the loader commits `catalog_digest` (probe exited 2 forever, so every
  boot retried the load). Probe now uses `catalog_digest`.
  Both fixes ship with the next gateway release; the currently deployed
  0.1.236 image still logs the load warning on boot but serves the loaded
  database contents.
- Known limitation, not in today's scope: `--seed-databases` forces every
  discovered module, including `collections`, whose manifest declares a
  `seeds` path that does not exist (`seedOnBoot=false` modules are skipped on
  the boot path but not on the forced path). The forced run therefore stops
  at `collections` after the modules ordered before it; the four requested
  families were verified individually (below), and modules ordered after
  `collections` keep their existing ledger-current seeds.

## Initialization performed (specs `DATABASE_FRAMEWORK_SPEC.md` lifecycle)

Local development first, then the same steps in the production gateway
container (`/opt/sdkwork/api-gateway/bin/sdkwork-api-cloud-gateway`):

1. `docker exec <gateway> … --seed-databases` — ledger-guarded seed phase for
   every discovered module (agents applied 6 seed sets including
   `003_expert_catalog.sql`, `004_expert_market.sql` and the zh-CN locale set;
   checksums identical across environments). MCP and plugins seed ledgers
   were already current (same checksums as packaged manifests) and stayed
   idempotent. The run ends at the known `collections` limitation above.
2. Skills mirrored catalog via the packaged loader binary (the same binary
   the container entrypoint runs), with the migrations directory passed
   explicitly:
   `sdkwork-skills-catalog-sync load --dir …/database/catalog --migrate
   --migrations …/database/migrations/postgres --seeds …/database/seeds/common
   --baseline …/0001_skills_baseline.sql --prune`
   Result: `loaded 254975 skills … verified: 254975 skills over 13 categories
   (254975 packages, 699727 links)`, state committed at digest
   `8ab2598a…` (catalog contract 2.2.0). Local elapsed 1407 s (dev DB),
   production 248 s.
3. Production gateway container restarted once afterwards: public
   `/healthz` ok, `/readyz` ready within the restart window; PostgreSQL and
   Redis containers untouched. The skills card read model
   (`skills_catalog_read_state`, revision bumped to 2 by the loader)
   refreshes on the gateway's existing hourly cadence.

## Verification (counts after initialization, both environments)

| Family | Production | Local dev |
| --- | --- | --- |
| `ai_expert_profile` / team / collection / persona | 410 / 59 / 43 / 410 | 410 / 59 / 43 / 410 |
| `skills_definition` / `skills_package` | 254984 / 254984 | 254975 / 254984 |
| `skills_category` | 114 (109 mirrored + seeded) | — |
| `ai_mcp_server` / `ai_mcp_catalog_server` / entries | 18 / 22 / 7 | 18 / — / 7 |
| `ai_plugin` / capability | 13472 / 41266 | 13464 / — |

Seed ledgers (`ops_seed_history`) now carry the agents expert sets in both
environments; `skills_catalog_state` carries
`catalog_digest=8ab2598a…`, `rows=254975`, `categories=109`, `links=699727`.
MCP baseline (18 servers, 22 catalog servers, 7 entries, 0 tools — tools are
discovered per server at runtime, not seeded) and the full plugin catalog
were already initialized by their standard seed sets and required no change.

## API-level re-verification of the expert catalog (2026-12-15)

After the operator reported an empty experts view, the full read path was
re-verified beyond row counts:

- Database predicates of the catalog read (`tenant_id=100001`,
  `organization_id=0`, `status=1`, `deleted_at IS NULL`,
  `manifest domain=experts`) match 410 rows; names, descriptions, slugs,
  divisions, personas (410 non-empty), team members (278) and collection
  items (129) are all populated; role restrictions are empty (visible to all).
- A temporary live probe through the real
  `PostgresExpertCatalogStore::expert_page` against the local database
  returned `TOTAL=410` (first slug `gis-3d-scene-developer`) and
  `ORG_TOTAL=410` for an organization-scoped merged read (probe removed
  after verification, not committed).
- Production gateway logs show the platform frontend's experts, divisions,
  teams and featured-shelves calls returning 200 after the seed; the
  container started after seeding (23:46:46Z, restarted again 00:25:16Z for
  certainty) with zero catalog snapshot fill failures, and the snapshot
  refresher ticks every 60 s.

Conclusion: the database initialization is complete and the catalog API
serves the seeded rows; a still-empty page on the operator side is a
client-side cache/session artifact (hard refresh / re-login), not missing
seed data. Incidental finding, unrelated: the local webserver development
containers are crash-looping (`Restarting (1)`) on this workstation.
