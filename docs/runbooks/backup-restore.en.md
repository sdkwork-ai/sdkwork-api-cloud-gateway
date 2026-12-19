# Backup And Restore Runbook (sdkwork-api-cloud-gateway)

Standard: the OEM installer-package profile in `OPERATIONS_SPEC.md` §5.4. Recovery points are
created at `/opt/deploy/sdkwork-api-cloud-gateway/backups/` and contain **only the Docker installer
control package** (image archive checksum, manifest, compose, deploy scripts, and domain-named OEM
metadata) with a `.sha256` sidecar. Live `env/*.env`, `release-state/`, databases, and runtime
volumes are explicitly excluded.

## 1. Capture

```bash
bin/backup.sh create --environment production --host ssh://ubuntu@api.birdcoder.com
bin/backup.sh list   --environment production --host ssh://ubuntu@api.birdcoder.com
```

`bin/docker-release.sh` and `bin/docker-deploy.sh upgrade` invoke this same module backup
automatically before synchronizing a new installer package; no separate database-backup command is
needed.

## 2. Verify

```bash
bin/backup.sh verify --environment production --host ssh://ubuntu@api.birdcoder.com
bin/backup.sh verify --environment production --host ssh://ubuntu@api.birdcoder.com \
  --set docker-install-package-0.1.246-20261219T200528Z.tar
```

Verification recomputes the `.sha256` and reads the tar listing; any mismatch fails closed.

## 3. Recovery

Installer-package recovery points intentionally contain no live configuration, database, or volume
state, so `bin/backup.sh restore` refuses in-place application. Recover through the verified
release rollback/redeploy path:

```bash
bin/docker-deploy.sh rollback --environment production --oem-domain <domain> --yes
# or explicitly redeploy a verified immutable version
bin/docker-release.sh --environment production --oem-domain <domain> --yes
```

`bin/backup.sh restore` verifies the selected package first, then refuses the unsafe in-place
restore and names these paths.

## 4. Retention and cleanup

The module keeps the newest **five** Docker installer packages. It sorts by modification time and
removes only exact `.tar` + `.sha256` names that pass the generation-name shape check. Legacy full
sets, nginx incident snapshots, and unrelated files are untouched.

Capture before `--purge`:
```bash
bin/backup.sh create --environment production --host ssh://ubuntu@api.birdcoder.com
bin/docker-deploy.sh down --environment production --purge --yes
```

This profile deliberately has no database connection keys and never runs `pg_dump`/`pg_restore`.
