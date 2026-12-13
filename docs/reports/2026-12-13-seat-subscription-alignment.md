# Seat subscription alignment: audit findings and landed fixes

Status: implemented, verified locally, and committed in the owning
repos — iam `8f6a50ad`, membership `ca793b5`, order `32a155e`,
enterprise-admin `2f9696f`. Gateway release packaging is the remaining
step.
Date: 2026-12-13.
Scope: `sdkwork-iam` enterprise seats, `sdkwork-membership` team seats,
`sdkwork-order` purchase chain, `sdkwork-enterprise-admin` seat console,
`sdkwork-cloudrouter` Token Plan surface. Reference behavior:
WorkBuddy enterprise seat management documentation (overview card,
assigned-members / department-policy tabs, specified-member /
department-auto / department-login allocation, blacklist, export).

## 1. Two ledgers, one vocabulary

The platform has two seat ledgers that must not be conflated:

| | IAM enterprise seats | Membership team seats |
|---|---|---|
| Subscription fact | Enterprise authorization order (`iam_application_enterprise_order`) | `membership_subscription` (team audience) |
| How seats are obtained | Publisher grant confirmed by the enterprise, or self-service subscribe (new) | Priced purchase (`memberships.orders.create` → cashier → webhook fulfillment) |
| Money | None in this ledger (authorization grant) | Server-priced per seat (`price × quantity`) |
| Assignment | Manual, department auto, department login (reconcile) | Manual assign, roster allocate, policy strict/flex |
| Admin surface | Enterprise-admin 席位管理 (`#/seats`) | CloudRouter Token Plan + admin memberships |

Alignment rule: each console speaks to exactly one ledger. The
enterprise-admin seat page is IAM-only; priced seat sales stay in the
membership ledger. A future billing bridge (pay → IAM order activation) is
explicitly future work, not a silent merge of the two.

## 2. Invariants (the aligned design)

1. One member holds at most one active seat per subscription/order,
   regardless of how many policies cover them.
2. Manual seats survive department changes; they are recycled only when
   the member/user is gone or blacklisted.
3. Automatic department-policy seats materialize for current and future
   department members and cannot be released individually (blacklist or
   policy deletion only). First-sign-in seats are releasable like manual
   seats and re-grant at next sign-in.
4. Tenant-wide (`enterprise_organization_id='0'`) orders resolve
   departments by their own organization; organization admins administer
   seats inside their organizations, department admins administer seats
   inside their departments, and only tenant/organization admins manage
   the order itself (resize, policies, blacklist).
5. Overview counts shown to a scoped admin describe that admin's scope,
   not the enterprise total.
6. Team purchase creates at most one bound (and one unbound) subscription
   per buyer/organization; renew/upgrade keep the audience and plan rank;
   an explicit renew quantity is the new term's total, an omitted quantity
   keeps the current pool.
7. Seat-priced packages enforce `seat_min..=seat_max` before payment;
   package-priced packages sell exactly one unit. `add_seats` requires a
   real organization scope and a seat-priced package of the current plan
   family, validated before money moves where the data is available.
8. Subscriptions expire through a 7-day grace period (`grace_until` is
   written at purchase/renewal; the sweep moves active → grace_period →
   expired). Seat reads never license an overdue, ungraced row.
9. `seats_used` is a recountable cache of the assignment ledger, never a
   decrement-by-plan counter.
10. Organization identity is stored canonically as the raw IAM subject
    string in both `subject_id` and `organization_id` for bound team rows;
    the numeric projection is a subject-struct concern only.

## 3. Defects found and fixed in this pass

### IAM (`sdkwork-iam`)

- Department-scoped seat list/export bound a `text[]` where the filter
  compared a scalar and never populated `organization_ids` — department
  admins got errors/empty lists. Filter now uses `ANY(...)` and scope
  resolution backfills organizations from bound departments.
- Tenant-wide (`'0'`) orders rejected all department policies, hid from
  organization admins' lists, and were unreachable by department admins;
  organization admins could also create them via subscribe by omitting
  the organization. All four paths fixed; subscribe now defaults an
  organization admin to their single organization, requires an explicit
  organization when they administer several, requires tenant scope for
  `'0'`, and validates the organization exists and is active.
- Login-triggered assignment could be starved by the shared 30s reconcile
  gate (plain requests consumed the login pass's window, attempts were
  recorded before running). The gate now keys on `include_login` and
  records only successful passes.
- Directory INSERT triggers were no-ops (NEW vs OLD NULL comparison), so
  automatic seats never materialized for joiners; manual seats of departed
  members leaked. Migration `0074` repairs the trigger functions and the
  reconcile release loop (manual seats recycle when member/user is gone;
  department changes still preserve them), folded into the baseline.
- Department/org deactivation never reconciled. Migration `0075` adds
  directory triggers; resize/authorize now invalidate the reconcile gate
  so freed/raised capacity converges on the next request.
- First-sign-in seats can now be released individually and in bulk
  (automatic seats remain policy/blacklist-only), matching the documented
  design. Department-scoped admins can assign/release seats inside their
  scope through the API (per-seat scope checks), while resize/policies/
  blacklist stay tenant/organization-only.
- Grants list now returns scope-filtered `activeSeatCount` for non-tenant
  scopes; subscription catalog excludes applications with a live order;
  concurrent subscribe maps the unique-index race to 409.

### Membership + order (`sdkwork-membership`, `sdkwork-order`)

- Team renew/upgrade could never find the current subscription (lookup
  was user-subject only), so paid webhooks retried forever. Validation now
  loads the bound organization subscription by subject string or numeric
  projection, treats grace period as renewable, guards duplicate bound
  purchases, and gives omitted renew quantities "keep current pool"
  semantics instead of shrinking to one seat or inflating past the paid
  count under strict policy.
- Duplicate bound purchases could orphan a second paid pool; bind now
  takes an organization-keyed advisory lock and counts
  `pending_activation` as subscribed.
- Order creation now loads `price_unit/seat_min/seat_max` and enforces
  catalog bounds before payment (package-priced = quantity 1, no
  expansion); `add_seats` rejects the `"0"` organization sentinel at
  command construction; purchase-intent reuse now fingerprint-checks
  payment method/product.
- Allocation seats the subscription owner first and skips per-member
  conflicts instead of aborting the batch; enabling `auto_assign_seat`
  (bind or policy update) now actually allocates.
- Reconcile recounts `seats_used` from the ledger and reports actual
  revoked rows; seat assignment takes the organization lock before
  picking the current subscription; seat-expansion loading filters by
  plan/package in SQL so fulfillment and refund snapshots agree.
- Backend reconcile DTO now serializes counters as int64 strings per its
  contract, and backend seat errors carry the business `reason` the app
  surface already exposed.
- Organization canonicalization: bound purchases store the raw subject
  string in `organization_id`; migration `0013` backfills historical
  bound rows in subscription and period tables.
- Grace period is real: `grace_until = expires_at + 7 days` at purchase
  and renewal, the lifecycle sweep transitions active → grace → expired,
  and the current-subscription read excludes rows past grace even before
  the sweep runs.

### Enterprise-admin console (`sdkwork-enterprise-admin`)

- Permission mirroring now matches the backend split (order management
  vs seat management), so department-scoped admins no longer get enabled
  buttons that always 403; resize is gated to active orders with the
  1,000,000 bound validated in-dialog.
- Subscribe is reachable at any time (header button), not only at zero
  orders; already-subscribed applications are excluded server-side and
  disabled in the picker; the chosen application's name prefills the seat
  name; the empty state keys off the unfiltered order list.
- Pool totals aggregate live orders only and are computed from the
  unfiltered collection; terminated orders tone correctly.
- Exclusion-collection failure now fails closed (assignment disabled)
  instead of reopening the picker with incomplete exclusions.
- Subscription page passes `status` to the grants list server-side
  (SDK contract gained the parameter) instead of filtering one page
  client-side; OrdersPage hides cancel/terminate without the manage
  permission.

### Membership customer surface (`sdkwork-membership` PC + CloudRouter host)

- Organization confirmation modal: rows now select locally; only the pay
  button commits (previously a row tap billed that organization
  immediately). Escape/backdrop dismissal added.
- Memberships-load failure is a distinct state (`organizationsUnavailable`
  + retry) and no longer masquerades as "no organization"; the overview's
  organization is synthesized as a billing choice when the list is
  unavailable.
- Expand mode disables other plan families with an explanation instead of
  selling them (fulfillment would reject them after payment); the buy
  button disables on out-of-bounds seat drafts instead of silently
  clamping.
- `organization_sign_in_required` is now also surfaced on the multi-org
  path and reset on cancel/success/new attempt; viewer role resolves by
  highest rank; the over-capacity warning keys off true over-capacity
  (`seats_used > seats_purchased`), not unlicensed members.

### Regression pass: test-harness truthfulness and remaining races

A second sweep re-ran every suite against real PostgreSQL instead of
accepting skipped/empty runs, and fixed what the real runs exposed:

- The IAM seat PostgreSQL suite had been passing vacuously: its
  `connect()` swallowed connection failures, so a wrong password still
  reported green. The fixture also lagged production columns
  (`metadata_json`, `created_by`, tenant-member `id`/`created_at`).
  Fixture fixed; with `SDKWORK_DATABASE_URL` set, a connection failure
  now fails the test loudly. Real result: 8/8, including subscribe
  activation, INSERT-trigger assignment, and recycling.
- The order e2e fixture still seeded TEXT ids into now-BIGINT catalog
  tables and lacked `seat_min`/`seat_max`; and its dispatch suite built
  a second pool straight from the URL, leaking DDL/DML into `public` on
  shared dev databases. Fixture ids/columns aligned, and the test-pool
  harness gained optional schema isolation
  (`SDKWORK_DATABASE_TEST_POSTGRES_SCHEMA`) shared by both pools, with
  schema creation serialized under the existing advisory lock.
- Intent-reuse fingerprinting (added for payment-selection safety)
  bound the per-attempt `clientRequestNo`, so 20 concurrent purchase
  attempts at one intent conflicted instead of deduplicating onto the
  single pending order. The request number is a transport identifier,
  not business payload: removed from the fingerprint (method/product/
  quantity/source/grant still bind), with a dedicated unit test and a
  distinct intent-reuse conflict message.
- Dispatch grab arbitration could surface a raw deadlock (40P01) to
  callers under concurrent load. `grab_task` now retries the whole
  attempt up to three times on deadlock/serialization contention; the
  attempt is replay-safe via its assigned-to-self idempotency check.
- Bulk seat release never reopened the IAM reconciliation window
  (single release and resize already did), so freed capacity waited out
  the gate interval before policy seats refilled. Bulk release now
  invalidates the tenant gate after commit, matching single release.
- Membership current-subscription resolution is unified: the admin
  single-organization read and the unbound-owner read now order by
  latest expiry (then creation), exactly like every app-side reader;
  the paginated admin list keeps creation order.
- Enterprise seat console: error banners no longer auto-dismiss after
  6s (only success notices fade), so a failed refresh cannot silently
  leave stale rows presented as current; four unwired panels from the
  first implementation round (unassigned/detail/analytics/activity)
  were removed as dead code.

## 4. Verification

- IAM: adapter unit tests 438 passed, route-standard 18/18, PostgreSQL seat
  suite 8/8 against a real database (subscribe activation, INSERT-trigger
  auto-assignment, departed-manual-seat recycling,
  department-deactivation recycling); `check:database` passes with
  migrations 0074/0075 folded. The backend-api PostgreSQL integration
  binary (22 tests) still requires a dedicated IAM-initialized test
  database — the shared dev database has no IAM baseline — which is an
  environment precondition, not a code failure: seeding stops at the
  first missing `iam_*` relation before any seat code runs.
- Membership: repository + both route crates pass; live PostgreSQL seat
  suites 20/20 (team seats, admin team seats, purchase/refund reversal,
  coupon revoke) plus angel-plan 2/2; `db:validate` passes with
  migration 0013.
- Order: service + routes suites pass; repository lib suite 108/108
  against a real database in an isolated schema (including the
  20-way concurrent purchase-intent test and the dispatch contract
  tests), stable across repeated runs.
- Enterprise-admin: seat DOM suite 19/19, Node suites 49/49, iam package
  84/85 (only the pre-existing `rolesWorkspace` failure), package
  typecheck own=0 (2 external errors owned by sibling WIP).
  Membership PC subscription package typechecks clean.
- Gateway: full `cargo check` currently blocked by the Windows
  aws-lc-sys native toolchain failure (pre-existing environment issue);
  IAM/membership/order crates themselves compile and test green, and the
  gateway already declares both membership surfaces and the IAM backend
  prefix that carry the new routes.

## 5. Remaining commercialization gaps (explicit, not silent)

1. **No payment rail on the IAM ledger.** Self-service subscribe opens an
   authorization order without collecting money because enterprise orders
   carry no price. Selling IAM seats commercially needs a priced catalog
   (application × seat price) and a payment→activation bridge into IAM;
   until then the priced path remains the membership ledger.
2. **IAM automatic allocation order** is join-time (tenant-member
   created_at), not owner-first; the enterprise owner concept lives in
   IAM organization ownership, which the reconcile function does not rank.
3. **Unlimited-mode (`all_members`) orders** have no seats by design;
   seat-console copy and training material should say so explicitly where
   mixed pools are shown.
4. **IAM backend-api PostgreSQL integration suite** needs a dedicated
   IAM-initialized test database (baseline + migrations); the shared dev
   database cannot host it. CI must provision that database to run the
   22 integration tests.
5. Release/deployment: owning-repo commits have landed (see Status);
   the remaining step is the gateway release. The gateway image build
   is currently blocked on this machine by the Windows aws-lc-sys
   linker failure, so the release build must run in the standard
   WSL/`bin/docker-image.sh` channel after a version bump.
