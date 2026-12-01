# Docs

Purpose: repository documentation, architecture notes, implementation plans, runbooks, changelogs,
and engineering decision records for SDKWork API Gateway.

Owner: `sdkwork-api-cloud-gateway` maintainers.

Allowed content: design notes, implementation plans, runbooks, release notes, architecture decision
records, and non-secret operational documentation.

Forbidden content: generated SDK output, runtime logs, private customer data, live secrets, local
machine state, and source config profiles that belong in `etc/`.

Related specs: `../sdkwork-specs/DOCUMENTATION_SPEC.md`,
`../sdkwork-specs/ARCHITECTURE_DECISION_SPEC.md`, and `../sdkwork-specs/SDKWORK_WORKSPACE_SPEC.md`.

Verification: documentation that changes runtime, API, SDK, packaging, or deployment expectations
must be backed by the relevant Cargo, pnpm, workflow, or package verification commands.

## Canon Documents

| Document | Path |
| --- | --- |
| Product PRD | [product/prd/PRD.md](product/prd/PRD.md) |
| Technical architecture | [architecture/tech/TECH_ARCHITECTURE.md](architecture/tech/TECH_ARCHITECTURE.md) |

## Operations

- [Ubuntu 与 Windows 源码发布和生产部署](guides/operator/SOURCE_DEPLOYMENT_UBUNTU_WINDOWS.md)
- [Docker Standalone 快速部署（WSL Ubuntu + Windows）](guides/operator/DOCKER_STANDALONE_QUICK_DEPLOY.md)
- [动态 CORS 策略与多级子域名泛域名（含生产 40301 复盘）](engineering/cors-dynamic-policy.md)
- [生产事故复盘：admin 访问 CORS 设置 40301（2026-12-01）](reports/2026-12-01-cors-settings-40301-root-cause.md)

## Canon Documents

| Document | Path |
| --- | --- |
| Product PRD | [product/prd/PRD.md](product/prd/PRD.md) |
| Technical architecture | [architecture/tech/TECH_ARCHITECTURE.md](architecture/tech/TECH_ARCHITECTURE.md) |

- [docs/product/prd/PRD.md](product/prd/PRD.md)
- [docs/architecture/tech/TECH_ARCHITECTURE.md](architecture/tech/TECH_ARCHITECTURE.md)

## Canon Documents

| Document | Path |
| --- | --- |
| Product PRD | [product/prd/PRD.md](product/prd/PRD.md) |
| Technical architecture | [architecture/tech/TECH_ARCHITECTURE.md](architecture/tech/TECH_ARCHITECTURE.md) |

- [docs/product/prd/PRD.md](product/prd/PRD.md)
- [docs/architecture/tech/TECH_ARCHITECTURE.md](architecture/tech/TECH_ARCHITECTURE.md)
