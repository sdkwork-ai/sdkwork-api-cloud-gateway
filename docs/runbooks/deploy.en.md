# Deploy Runbook (sdkwork-api-cloud-gateway)

Environments: `development|test|staging|demo|production`. Commands default to the local WSL target; add
`--host ssh://[user@]host[:port]` for a remote host.

## 0. One-command OEM release (recommended)

```bash
bin/docker-release.sh --environment production --oem-domain birdcoder.com \
  --version <new-immutable-version> --yes
```

The explicit domain selects one OEM. The script runs fast unit/schema/migration preflight,
immutable image build or verified reuse, fresh OEM-isolated packaging, artifact readback,
installer-only backup (newest five, no database), deploy, and health checks. Add `--dry-run` for
the plan. Repeating the same healthy release is a no-op; no tracked profile edits or mtime-based
bundle guessing are involved.

## 1. Build and package

```bash
bin/docker-image.sh build                       # tag from agent.app.config.json
bin/docker-image.sh save -o dist/image.tar.gz   # emits .tar.gz + .sha256
bin/apps-package.sh pc production               # browser artifacts
bin/apps-package.sh h5 production
```

## 2. Install / upgrade

```bash
# production requires --yes
bin/docker-deploy.sh install --environment development
bin/docker-deploy.sh install --environment demo --replicas 2
bin/docker-deploy.sh install --environment production --yes
bin/docker-deploy.sh upgrade  --environment demo --image-tag 0.1.1
```

`install` syncs the bundle to `/opt/deploy/sdkwork-api-cloud-gateway/bundle`, loads the image, starts
instances 1..N and waits for the health gate.

## 3. Verify

```bash
bin/docker-deploy.sh status --environment demo
bin/doctor.sh --environment demo          # aggregated diagnostics (9 checks)
```

## 4. Version rollback

```bash
bin/docker-deploy.sh rollback --environment demo              # previous version
bin/docker-deploy.sh rollback --environment demo --to 0.1.0   # named version
bin/docker-deploy.sh status  --environment demo
```

## 5. Retire

```bash
bin/docker-deploy.sh down --environment demo
bin/docker-deploy.sh stop    --environment demo                  # stop (keeps containers and volumes; no repackage)
bin/docker-deploy.sh start   --environment demo                  # start a stopped stack (embedded deps first)
bin/docker-deploy.sh restart --environment demo                  # restart app instances only (deps and gateway stay up)
bin/docker-deploy.sh down --environment demo --purge --yes
```
