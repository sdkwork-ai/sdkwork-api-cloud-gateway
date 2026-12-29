# IAM Account Operations

This deployment bundles the server-only `iam-account` command owned by
`sdkwork-iam/tools/account-operations/iam-account/`
(`sdkwork-specs/IAM_ACCOUNT_OPERATIONS_SPEC.md`). The command has no listener
and is never exposed through HTTP, CGI, or an agent capability.

## Operation profile

Map the deployed gateway configuration to a non-secret profile file (mode
0600) on the server; never put a database URL or password in the profile:

```json
{
  "schemaVersion": 1,
  "kind": "sdkwork.iam.account-operation-profile",
  "environment": "production",
  "databaseName": "sdkwork_ai_prod",
  "iamBaseUrl": "http://127.0.0.1:3905",
  "publicHost": "api.<domain>",
  "oem": { "domain": "<domain>" },
  "appId": "sdkwork-iam",
  "tenantId": "100001",
  "organizationId": "0"
}
```

The IAM endpoint is the deployed loopback/private gateway origin. The
environment and database name are evidence of the target, not authorization
selectors.

## Usage

Run on the deployment server after the new image (with IAM migration `0086`)
is healthy. Passwords arrive through protected files/stdin or a hidden
interactive prompt, never argv:

```bash
sudo ./iam-account register \
  --profile /etc/sdkwork/iam-account.production.json \
  --actor admin \
  --actor-password-stdin /run/secrets/iam-admin-password \
  --user ops \
  --account-type ops \
  --password-stdin /run/secrets/iam-account-password

sudo ./iam-account reset-password \
  --profile /etc/sdkwork/iam-account.production.json \
  --actor admin \
  --actor-password-stdin /run/secrets/iam-admin-password \
  --user ops \
  --password-stdin /run/secrets/iam-new-password

sudo ./iam-account assign-role \
  --profile /etc/sdkwork/iam-account.production.json \
  --actor admin \
  --actor-password-stdin /run/secrets/iam-admin-password \
  --user ops \
  --role platform_ops \
  --role app_user

./iam-account list-account-types
```

Built-in account types include `admin`, `manager`, `developer`,
`open_developer`, `ops`, `finance`, `content_operator`, and `publisher`. The
retired `operator` type fails closed. Deployment-specific account types can be
merged with `--account-types-overlay <file>` without rebuilding the command.

`register` is idempotent and never changes an existing password; use
`reset-password` for rotation. Both resolve active IAM roles and verify a real
login after the mutation. Organization roles bind through an active
organization membership; tenant roles bind at tenant scope.

## Deployment-local initial access token

Every install bundle also ships the server-only `app-access-token` wrapper
(`APP_ACCESS_TOKEN_SPEC.md` §10). It resolves the deployment's tenant, default
application anchor, and deployment profile from `env/<environment>.env` and
`oem/<environment>.env`:

```bash
# TENANT-level public application token (organization_id=0)
./app-access-token --environment production

# ORGANIZATION-level public application token
./app-access-token --environment production --app-id <deploy-app-anchor> \
  --organization-id <organization-id> --scope organization \
  --runtime-target browser --permission-scope iam:self

# Explicit tenant scope for another application anchor
./app-access-token --environment production --tenant-id 100001 \
  --app-id <deploy-app-anchor> --organization-id 0 --scope tenant
```

The wrapper prints the public `alg:none` isolation token (never a private
session credential) and works for both standalone and cloud bundles.
