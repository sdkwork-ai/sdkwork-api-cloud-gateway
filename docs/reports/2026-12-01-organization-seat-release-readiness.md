# Organization seat management: release readiness

Status: **code complete and committed; not yet deployed.**
Last updated: 2026-12-01.

## What shipped (code)

Three repositories, all committed on `main`:

| Repository | Commit | Content |
|---|---|---|
| `sdkwork-iam` | `23c9dcf1` | The organization creator now owns the organization it creates; the console surfaces the server `ProblemDetail.detail` instead of an opaque "create failed". |
| `sdkwork-membership` | `fced0ab` | Admin organization seat operations (list / assign / release / policy / reconcile / allocate) on `AdminMembershipStore`, the admin and app HTTP routes, and both regenerated TypeScript SDKs. |
| `sdkwork-cloudrouter` | `90bcce449` | The admin "Organization Licensing > Organization Seats" console, the Token Plan "fill free seats" action, and en-US / zh-CN copy. |

### Why this matters commercially

An organization normally has far more members than purchased seats. Before this
change the platform could sell seats but an operator could not grant one: the
membership centre had no seat surface, and the `auto_assign_seat` flag was
stored and never executed, so a customer who bought ten seats and left the switch
on still saw ten available forever.

The capacity model is now consistent across storage, API, the admin console and
the customer-facing team surface:

- Membership is never capped by purchased seats. Every member keeps their
  account; only members holding a seat receive subscription benefits.
- `strict` refuses an assignment past `seats_purchased`.
- `flex_overflow` allows billable over-assignment, and the console reports the
  overflow instead of hiding it.
- Allocation fills free seats from the active roster and stops exactly at
  `seats_purchased`. It is idempotent and shares one authorization core with the
  admin route, so the IAM `TEAM_SEAT_MANAGE` decision cannot be bypassed on
  either entry point.

## Verification (all re-run from the committed trees)

- `admin_team_seats_live_postgres`: 6/6 against a real PostgreSQL schema
  (capacity refusal, non-member refusal, flex overflow, strict-switch refusal
  while over capacity, organization scoping, reconciliation idempotence,
  allocation stopping at capacity).
- `team_seats_live_postgres`: 2/2 (app-surface allocation from the principal).
- Membership workspace `cargo test` across the repository, backend-api and
  app-api crates: no failures.
- `iam_backend_postgres_integration` organization-ownership regression: 1/1;
  IAM backend route standard: 18/18.
- Frontend: `admin-team-seats-service.runtime.test.ts` 7/7,
  `admin-membership-plans.dom.test.tsx` 4/4, `typecheck-owned-sources` passes,
  `check-i18n-standard` passes (1350 files).
- Standards: Rust crate naming 0 error, Rust manifest 0 error, API response
  envelope and pagination checks pass, SDK generation standard aligned.

## What is blocking deployment

Two conditions, both outside the code change, both confirmed repeatedly:

### 1. The build host has no Docker access

```
/var/run/docker.sock   root:docker, mode 0660  -> not readable by the build user
group docker (gid 123) has no members
sudo -n                a password is required
```

`bin/docker-image.sh` bridges to WSL correctly; it fails at the Docker daemon
socket. Resolve once, then reopen the WSL session:

```bash
sudo usermod -aG docker $USER
```

### 2. The gateway working tree carries another author's unfinished work

`git status` in `sdkwork-api-cloud-gateway` shows 10 modified/untracked paths for
an in-progress CORS `40301` fix (`platform_authority.rs`, `cors_admin.rs`, and
related docs). `agent.app.config.json` already reads `0.1.172` and its release
note describes **only** the CORS fix — it does not mention seat management.

Building `0.1.172` today would publish the CORS work together with the seat
work, and the published release note would not match the shipped content.

## Release procedure once unblocked

Either resolve the Docker permission and ship `0.1.172` (after adding the seat
items to its release note), or cut a clean version that contains only the seat
work:

```bash
cd sdkwork-api-cloud-gateway
# Set release.currentVersion / latest.BETA / notes[] to the new tag first.
bin/docker-image.sh build --image-tag <new-version>
bin/docker-deploy.sh install --environment production --yes
bin/docker-deploy.sh status --environment production
```

Suggested release-note additions (seat work):

- `membership: organization seat operations on the admin surface (list, assign, release, policy, reconcile, allocate)`
- `membership: auto-assign becomes an executed operation, filling free seats from the IAM roster and stopping at the purchased count`
- `iam: the organization creator owns the organization it creates, so a new organization appears in the creator's list`
- `cloudrouter: admin "Organization Licensing > Organization Seats" console and Token Plan "fill free seats" action`
- `verification: admin/app seat lifecycle suites against live PostgreSQL, router unit tests, service contract tests, i18n and owned-source typecheck`

## Notes for the release operator

- The gateway consumes membership and IAM through `path` dependencies
  (`sdkwork-api-membership-assembly` -> `sdkwork-routes-membership-{app,backend}-api`),
  so the rebuild picks up the committed routes automatically.
- Production currently has **zero** sold team subscriptions
  (`membership_subscription where subject_type = 'organization'`), so no seat
  backfill is required at deploy time.
- Four production organizations created before the IAM fix were backfilled with
  creator ownership on 2026-12-01; that data change is already committed in the
  database and does not depend on this release.
