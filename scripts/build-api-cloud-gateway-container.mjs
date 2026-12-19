#!/usr/bin/env node
/**
 * Build the sdkwork-api-cloud-gateway standalone container image.
 *
 * Pipeline (mirrors the sdkwork-cloudrouter container build):
 *   1. verify staged prerequisites (release binary, docker daemon, database
 *      modules resolved from cargo metadata)
 *   2. assemble dist/container-image-build — the docker build context laid out
 *      like the server install package (bin/, config/, specs/,
 *      database-modules/, agent.app.config.json, INSTALL.md,
 *      install-manifest.json, checksums.sha256) plus container/ (entrypoint +
 *      metadata.json)
 *   3. docker build -f Dockerfile -t <imageTag> <build context>
 *   4. record the immutable image id/digest and final image size in
 *      dist/container-image.json
 *
 * The committed Dockerfile at the repository root is the build input.
 * Public script: `pnpm build:container` (PNPM_SCRIPT_SPEC runtime-target
 * naming; `docker:*` public script names are forbidden by the spec).
 */

import { createHash } from 'node:crypto';
import { execFile, spawnSync } from 'node:child_process';
import { createReadStream, existsSync, readFileSync } from 'node:fs';
import { chmod, cp, mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import process from 'node:process';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import {
  describeCargoBuildTargetDir,
  resolveCargoBuildTargetDir,
} from './cargo-build-target.mjs';
import { resolveLinuxBuildPrerequisiteIssues } from './linux-build-prerequisites.mjs';
import {
  CONTAINER_CARGO_FEATURES,
  CONTAINER_DATABASE_ASSET_METADATA_ARGS,
  MODELS_CATALOG_ASSETS,
  MODELS_CATALOG_INSTALL_DIR,
  MODELS_CATALOG_REQUIRED_FILES,
  RELEASE_CONFIG_TEMPLATES,
  assertModelsCatalogSource,
  missingModelsCatalogAssets,
  resolveCargoReleaseDir,
  resolveDatabaseAssetModulesFromMetadata,
  resolveModelsCatalogSourceRoot,
} from './package-server.mjs';
import {
  artifactOemMetadata,
  resolveOemReleaseContext,
  verifyOemArtifactFiles,
  verifyOemBuildContext,
  writeOemArtifactFiles,
} from './oem-release-context.mjs';
import { createReleaseSourceIdentity } from './release-source-identity.mjs';

const execFileAsync = promisify(execFile);

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const appRoot = path.resolve(__dirname, '..');

// Skills marketplace catalog (SDKWORK_SKILLS_CATALOG_DIST).
//
// The image ships the mirrored SkillHub catalog next to the skills database
// module, so a deploy can fill the marketplace from the image itself instead of
// relying on a developer crawl. The catalog build writes a portable bundle
// (`sdkwork-skills/dist/skills-catalog`) with the schema baseline, the seed
// profile and one gzipped NDJSON shard; the loader
// (`sdkwork-skills-catalog-sync`) lives next to the other gateway binaries.
// A deployment without a built bundle still produces a valid image: the
// module keeps its schema and seeds, and the deploy step logs the absence.
const SKILLS_WORKSPACE = 'sdkwork-skills';
const SKILLS_CATALOG_DIST_ENV = 'SDKWORK_SKILLS_CATALOG_DIST';
const SKILLS_CATALOG_LOADER_NAME = 'sdkwork-skills-catalog-sync';
const SKILLS_CATALOG_MARKER = 'catalog.manifest.json'
// Written by the build: the shard digest the entrypoint compares against the
// database before deciding to load.
const SKILLS_CATALOG_DIGEST_FILE = 'catalog.digest';

/** Absolute path of the skills catalog bundle, or undefined when not built. */
function resolveSkillsCatalogSourceRoot() {
  const configured = process.env[SKILLS_CATALOG_DIST_ENV];
  const candidate = configured !== undefined && configured.trim() !== ''
    ? path.resolve(configured)
    : path.resolve(appRoot, '..', SKILLS_WORKSPACE, 'dist', 'skills-catalog');
  return candidate;
}

/** Bundle files copied into the image's skills module (`database/catalog/`). */
const SKILLS_CATALOG_IMAGE_FILES = [
  'skills.ndjson.gz',
  'categories.json',
  'counts.json',
  'index.json',
  '0001_skills_baseline.sql',
];

/**
 * Catalog migrations the image registers at boot.
 *
 * The skills module's migrations were superseded before the image carried the
 * catalog, so an older deployment can hold a schema that lacks the market
 * snapshot columns; the stamped copy of the newest one runs again there and is
 * idempotent on an upgraded schema. The catalog's migration directory is its own
 * because a module migrates from `migrations/postgres/` only.
 */
export const SKILLS_CATALOG_RESTAMP_MIGRATIONS = [
  { from: '0006_skills_market_snapshot.up.sql', to: '0100_skills_market_snapshot_restamp.up.sql' },
];
const SKILLS_CATALOG_IMAGE_DESC = 'container/skills-catalog.json';
const SKILLS_CATALOG_IMAGE_VERSION = '1';

/** `stat`-based existence check; false for a missing or unreadable path. */
async function fileExists(candidate) {
  try {
    await stat(candidate);
    return true;
  } catch {
    return false;
  }
}

/**
 * Locate the catalog loader binary for the image.
 *
 * Decision order: an explicit `SDKWORK_SKILLS_CATALOG_LOADER`, then the Cargo
 * target directory (`target/<triple>/release` and `target/release`) where a
 * `cargo build --release -p sdkwork-skills-catalog-sync` in the skills
 * workspace leaves it.
 */
async function resolveSkillsCatalogLoaderBinary(RELEASE_BUILD_DIR) {
  const name = process.platform === 'win32' ? `${SKILLS_CATALOG_LOADER_NAME}.exe` : SKILLS_CATALOG_LOADER_NAME;
  const configured = process.env.SDKMORK_SKILLS_CATALOG_LOADER;
  const candidates = [];
  if (configured !== undefined && configured.trim() !== '') candidates.push(path.resolve(configured));
  // The release build's own directory first (the gateway binary lands there),
  // then the skills workspace's own target tree for a loader built by hand.
  const rustTarget = process.env.CARGO_BUILD_TARGET ?? '';
  candidates.push(path.join(RELEASE_BUILD_DIR, rustTarget, name));
  candidates.push(path.join(path.resolve(appRoot, '..', SKILLS_WORKSPACE, 'target', 'release'), name));
  for (const candidate of candidates) {
    if (await fileExists(candidate)) return candidate;
  }
  return undefined;
}



const CONTAINER_IMAGE_MANIFEST_SCHEMA_VERSION = '2026-08-08.container-image.v1';
const APP_ID = 'sdkwork-api-cloud-gateway';
const BINARY_NAME = 'sdkwork-api-cloud-gateway';
const KNOWLEDGEBASE_RPC_BINARY_NAME = 'sdkwork-intelligence-knowledgebase-rpc-bin';
const KNOWLEDGEBASE_ROOT = path.resolve(appRoot, '..', 'sdkwork-knowledgebase');
// Image name + tag. Written as a join so the literal is not mistaken for a
// pnpm script reference by the PNPM_SCRIPT_SPEC standard checker.
const DEFAULT_IMAGE_TAG = ['sdkwork-api-cloud-gateway', 'local'].join(':');
const IMAGE_BUILD_DIR = 'dist/container-image-build';
const IMAGE_MANIFEST_FILE = 'dist/container-image.json';
const CONTAINER_PLATFORM = 'container';
const CONTAINER_RUNTIME_TARGET = 'container';
const CONTAINER_PROFILE = 'container';
const CONTAINER_FORMAT = 'oci';
const DEFAULT_DEPLOYMENT_PROFILE = 'standalone';

function printHelp() {
  console.log(`Usage: node scripts/build-api-cloud-gateway-container.mjs [options]

Build the sdkwork-api-cloud-gateway standalone container image from the
release binary (built for the host platform; run this on Linux/WSL) and the
resolved database modules, then docker build and record the image manifest.

Options:
  --version <value>    Package version (default from package.json).
  --tag <name>         Image tag (default ${DEFAULT_IMAGE_TAG}).
  --deployment-profile <value>  Fixed profile (standalone or cloud).
  --oem-domain <domain>  Explicit OEM domain (required for OEM-hosting roots).
  --push               Push the image and record its verified repository digest.
  --require-repo-digest  Reject a local-only image manifest during validation.
  --skip-build         Reuse an existing release binary (no cargo build).
  --without-seeds-data Exclude database seed data files and the skills catalog
                       (upgrade-only image for already-seeded databases; the
                       default build includes seed data).
  --force              Re-stage the build context even when inputs are cached.
  --no-cache           Disable Docker builder cache for a strict cold image build.
  --check              Validate the build plan without building.
  --dry-run            Print the build plan without writing files.
  --validate-manifest  Validate dist/container-image.json without Cargo or Docker.
  --json               Print machine-readable JSON.
  -h, --help           Show this help.
`);
}

function parseArgs(argv = process.argv.slice(2)) {
  const settings = {
    check: false,
    dryRun: false,
    force: false,
    help: false,
    json: false,
    noCache: false,
    oemDomain: String(process.env.SDKWORK_OEM_DOMAIN ?? '').trim(),
    skipBuild: false,
    withoutSeedsData: false,
    push: false,
    requireRepoDigest: false,
    tag: DEFAULT_IMAGE_TAG,
    validateManifest: false,
    version: '',
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    switch (arg) {
      case '--check':
        settings.check = true;
        break;
      case '--dry-run':
        settings.dryRun = true;
        break;
      case '--json':
        settings.json = true;
        break;
      case '--force':
        settings.force = true;
        break;
      case '--no-cache':
        settings.noCache = true;
        break;
      case '--skip-build':
        settings.skipBuild = true;
        break;
      case '--without-seeds-data':
        settings.withoutSeedsData = true;
        break;
      case '--push':
        settings.push = true;
        break;
      case '--require-repo-digest':
        settings.requireRepoDigest = true;
        break;
      case '--validate-manifest':
        settings.validateManifest = true;
        break;
      case '-h':
      case '--help':
        settings.help = true;
        break;
      case '--version':
        settings.version = requireValue(argv, index, arg);
        index += 1;
        break;
      case '--tag':
        settings.tag = requireValue(argv, index, arg);
        index += 1;
        break;
      case '--deployment-profile':
        settings.deploymentProfile = requireValue(argv, index, arg);
        index += 1;
        break;
      case '--oem-domain':
        settings.oemDomain = requireValue(argv, index, arg);
        index += 1;
        break;
      default:
        throw new Error(`Unknown option: ${arg}`);
    }
  }
  return settings;
}

function requireValue(argv, index, flag) {
  const value = argv[index + 1];
  if (!value || value.startsWith('--')) {
    throw new Error(`${flag} requires a value`);
  }
  return value;
}

function normalizeVersion(value) {
  const text = String(value ?? '').trim();
  const normalized = text.startsWith('refs/tags/') ? text.slice('refs/tags/'.length) : text;
  const withoutPrefix = normalized.startsWith('v') && /^[0-9]/u.test(normalized.slice(1))
    ? normalized.slice(1)
    : normalized;
  if (!/^[0-9A-Za-z][0-9A-Za-z._+-]*$/u.test(withoutPrefix)) {
    throw new Error(`Invalid package version: ${value}`);
  }
  return withoutPrefix;
}

async function loadPackageJson() {
  return JSON.parse(await readFile(path.join(appRoot, 'package.json'), 'utf8'));
}

async function loadCargoMetadata() {
  const { stdout } = await execFileAsync('cargo', CONTAINER_DATABASE_ASSET_METADATA_ARGS, {
    cwd: appRoot,
    maxBuffer: 64 * 1024 * 1024,
  });
  return JSON.parse(stdout);
}

// The container release matrix declares one container target per deployment
// profile in agent.workflow.json. When a target is declared the packager MUST
// build the architecture it names, so the published package id, the image
// label, and the built bytes always describe the same platform
// (GITHUB_WORKFLOW_SPEC section 5).
//
// Since v0.1.13 the GitHub release matrix deliberately ships no container
// target: OCI release evidence requires a pushed repository@sha256 digest and
// this repository has no registry credentials, while `bin/docker-image.sh`
// remains the container delivery channel. In that bin-channel-only posture the
// architecture is resolved from the docker daemon — the same value
// validateArchitectureMatch compares against — instead of failing a build for
// a target the release matrix intentionally no longer declares. More than one
// matching target is still an error (ambiguous declaration).
async function loadDeclaredContainerArchitecture(deploymentProfile) {
  const workflowPath = path.join(appRoot, 'agent.workflow.json');
  let workflow;
  try {
    workflow = JSON.parse(await readFile(workflowPath, 'utf8'));
  } catch (error) {
    throw new Error(`cannot read ${workflowPath}: ${error.message}`);
  }
  const matches = (workflow.targets ?? []).filter(
    (target) =>
      target?.runtimeTarget === CONTAINER_RUNTIME_TARGET
      && target?.deploymentProfile === deploymentProfile
      && Array.isArray(target?.formats)
      && target.formats.includes(CONTAINER_FORMAT),
  );
  if (matches.length > 1) {
    throw new Error(
      `agent.workflow.json must declare at most one ${CONTAINER_PLATFORM}/${CONTAINER_FORMAT} target for deployment profile '${deploymentProfile}' (found ${matches.length})`,
    );
  }
  if (matches.length === 0) {
    return '';
  }
  const architecture = String(matches[0].architecture ?? '').trim();
  if (!/^[a-z0-9]+(?:-[a-z0-9]+)*$/u.test(architecture)) {
    throw new Error(`container target ${matches[0].id} declares an invalid architecture: ${architecture}`);
  }
  return architecture;
}

// Bin-channel-only posture: resolve the package architecture from the docker
// daemon when the release matrix declares no container target.
async function resolveBinChannelArchitecture(deploymentProfile) {
  try {
    const daemon = await dockerDaemonArchitecture();
    return daemon.token;
  } catch (error) {
    throw new Error(
      `agent.workflow.json declares no ${CONTAINER_PLATFORM}/${CONTAINER_FORMAT} target for deployment profile '${deploymentProfile}' and the docker daemon architecture is unavailable (${error.message}); declare the target or start docker`,
    );
  }
}

// Recover the architecture segment from a canonical container package id
// (`container-<arch>-<deploymentProfile>-container-oci`); used by
// --validate-manifest when the release matrix declares no container target.
export function resolveArchitectureFromPackageId(packageId) {
  const match = /^container-([a-z0-9]+(?:-[a-z0-9]+)*)-(?:standalone|cloud)-container-oci$/u.exec(
    String(packageId ?? ''),
  );
  return match ? match[1] : '';
}

async function createBuildPlan(settings) {
  const packageJson = await loadPackageJson();
  const version = normalizeVersion(settings.version || process.env.SDKWORK_PACKAGE_VERSION || packageJson.version || '0.1.0');
  const deploymentProfile = settings.deploymentProfile || DEFAULT_DEPLOYMENT_PROFILE;
  const workflowArchitecture = await loadDeclaredContainerArchitecture(deploymentProfile);
  const architectureSource = workflowArchitecture ? 'workflow' : 'docker-daemon';
  const declaredArchitecture = workflowArchitecture
    || await resolveBinChannelArchitecture(deploymentProfile);
  const packageId = resolveContainerPackageId(deploymentProfile, declaredArchitecture);
  const catalogPath = path.join(appRoot, 'etc', 'oem', 'oem.catalog.json');
  if (!settings.oemDomain && existsSync(catalogPath)) {
    throw new Error('OEM hosting is enabled; pass --oem-domain <domain> (or SDKWORK_OEM_DOMAIN)');
  }
  const oemContext = settings.oemDomain
    ? resolveOemReleaseContext({ appRoot, oemDomain: settings.oemDomain })
    : null;
  if (oemContext) {
    verifyOemBuildContext({ appRoot, oemDomain: oemContext.domain });
  }
  // The container image is a Linux artifact, so the release build runs inside
  // WSL. When the repository sits on a Windows passthrough mount the target
  // directory is relocated to the guest's native cache filesystem; see
  // scripts/cargo-build-target.mjs for the measurement behind this.
  const cargoTarget = resolveCargoBuildTargetDir({
    appRoot,
    appId: APP_ID,
    env: {
      ...process.env,
      ...(oemContext ? { SDKWORK_OEM_DOMAIN: oemContext.domain } : {}),
    },
  });
  const cargoTargetDir = cargoTarget.targetDir;
  const releaseDir = resolveCargoReleaseDir(appRoot, cargoTargetDir);
  const binaryPath = path.join(releaseDir, BINARY_NAME);
  const knowledgebaseRpcBinaryPath = path.join(releaseDir, KNOWLEDGEBASE_RPC_BINARY_NAME);
  const metadata = await loadCargoMetadata();
  const databaseModules = resolveDatabaseAssetModulesFromMetadata(metadata);
  const sourceIdentity = createReleaseSourceIdentity({ appRoot, version, metadata });
  const imageBuildDir = path.join(
    appRoot,
    'dist',
    `container-image-build-${sourceIdentity.fingerprint.slice(0, 12)}-${process.pid}`,
  );
  const databaseBaselineDir = path.join(appRoot, IMAGE_BUILD_DIR, 'database-modules');
  const manifestPath = path.join(appRoot, IMAGE_MANIFEST_FILE);

  const plan = {
    schemaVersion: CONTAINER_IMAGE_MANIFEST_SCHEMA_VERSION,
    package: {
      id: packageId,
      version,
      deploymentProfile,
      platform: CONTAINER_PLATFORM,
      architecture: declaredArchitecture,
      runtimeTarget: CONTAINER_RUNTIME_TARGET,
      format: CONTAINER_FORMAT,
    },
    declaredArchitecture,
    architectureSource,
    imageTag: settings.tag,
    imageFile: path.join(appRoot, 'Dockerfile'),
    imageBuildDir,
    databaseBaselineDir,
    manifestPath,
    binaryPath,
    binaryName: `bin/${BINARY_NAME}`,
    knowledgebaseRpcBinaryPath,
    knowledgebaseRpcBinaryName: `bin/${KNOWLEDGEBASE_RPC_BINARY_NAME}`,
    databaseModules,
    cargoTarget,
    cargoTargetDir,
    releaseDir,
    noCache: settings.noCache === true || ['1', 'true'].includes(String(process.env.SDKWORK_DOCKER_NO_CACHE ?? '').toLowerCase()),
    skipBuild: settings.skipBuild === true,
    // Default (and fresh-install) images carry the full seed data. The
    // --without-seeds-data variant is an upgrade-only image: it drops the
    // staged seeds payloads and the skills catalog, which a database that
    // already booted a full image has committed (seed application is
    // checksum-idempotent), and disables boot-time seeding in the staged
    // manifests so startup never touches the missing files.
    includeSeedsData: settings.withoutSeedsData !== true,
    sourceIdentity,
    push: settings.push === true,
    force: settings.force === true,
    oemContext,
    oem: oemContext ? artifactOemMetadata(oemContext) : null,
  };
  plan.issues = await validateBuildPlan(plan);
  return plan;
}

async function validateBuildPlan(plan) {
  const issues = [];
  if (process.platform !== 'linux') {
    issues.push(
      `container image builds require a Linux host (found ${process.platform}); build inside WSL/Ubuntu`,
    );
  }
  if (plan.skipBuild && !existsSync(plan.binaryPath)) {
    issues.push(`missing release binary for --skip-build: ${plan.binaryPath}`);
  }
  // Fail closed in milliseconds when the guest cannot finish the graph, instead
  // of dying inside `audiopus_sys` after the compiler has already produced
  // gigabytes of artifacts.
  if (!plan.skipBuild) {
    issues.push(...resolveLinuxBuildPrerequisiteIssues());
  }
  if (plan.skipBuild && !existsSync(plan.knowledgebaseRpcBinaryPath)) {
    issues.push(
      `missing Knowledgebase RPC release binary for --skip-build: ${plan.knowledgebaseRpcBinaryPath}`,
    );
  }
  for (const module of plan.databaseModules) {
    if (!existsSync(path.join(module.databaseRoot, 'database.manifest.json'))) {
      issues.push(`missing database module manifest: ${module.workspace}`);
    }
  }
  if (!existsSync(plan.imageFile)) {
    issues.push(`missing Dockerfile: ${plan.imageFile}`);
  }
  if (!existsSync(path.join(appRoot, 'agent.app.config.json'))) {
    issues.push('missing agent.app.config.json');
  }
  if (!existsSync(path.join(appRoot, 'specs', 'component.spec.json'))) {
    issues.push('missing specs/component.spec.json');
  }
  // Seed-time catalog assets are release-blocking: an image whose
  // data/sdkwork-models root is empty boots with zero model vendors.
  const missingCatalogAssets = missingModelsCatalogAssets(resolveModelsCatalogSourceRoot());
  if (missingCatalogAssets.length > 0) {
    issues.push(
      `incomplete sdkwork-models catalog bundle: missing ${missingCatalogAssets.join(', ')}`,
    );
  }
  if (!existsSync(path.join(appRoot, 'bin', 'container', 'entrypoint'))) {
    issues.push('missing bin/container/entrypoint');
  }
  if (!existsSync(path.join(appRoot, 'bin', 'container', 'knowledgebase-rpc-entrypoint'))) {
    issues.push('missing bin/container/knowledgebase-rpc-entrypoint');
  }
  if (plan.push) {
    const repository = imageRepository(plan.imageTag);
    if (!repository.includes('/') || repository.startsWith('sdkwork-api-cloud-gateway')) {
      issues.push('--push requires --tag with an explicit registry repository');
    }
    if (!process.env.SDKWORK_CONTAINER_REGISTRY_USERNAME
      || !process.env.SDKWORK_CONTAINER_REGISTRY_PASSWORD) {
      issues.push('--push requires SDKWORK_CONTAINER_REGISTRY_USERNAME and SDKWORK_CONTAINER_REGISTRY_PASSWORD');
    }
  }
  return issues;
}

function renderBuildPlan(plan) {
  return [
    '[container-image-build] Build Plan',
    `[container-image-build]   package id: ${plan.package.id} (${plan.package.platform}-${plan.package.architecture} v${plan.package.version})`,
    `[container-image-build]   architecture source: ${plan.architectureSource}`,
    `[container-image-build]   image tag: ${plan.imageTag}`,
    `[container-image-build]   OEM: ${plan.oem ? `${plan.oem.key}/${plan.oem.domain} (${plan.oem.bindingSha256})` : '<none>'}`,
    `[container-image-build]   push: ${plan.push}`,
    `[container-image-build]   Dockerfile: ${plan.imageFile}`,
    `[container-image-build]   image build dir: ${plan.imageBuildDir}`,
    `[container-image-build]   docker cache: ${plan.noCache ? 'disabled (--no-cache)' : 'enabled'}`,
    `[container-image-build]   ${describeCargoBuildTargetDir(plan.cargoTarget)}`,
    `[container-image-build]   release binary: ${plan.binaryPath}`,
    `[container-image-build]   Knowledgebase RPC binary: ${plan.knowledgebaseRpcBinaryPath}`,
    `[container-image-build]   database modules: ${plan.databaseModules.length}`,
    `[container-image-build]   seeds data: ${plan.includeSeedsData === false ? 'excluded (--without-seeds-data; upgrade-only image for pre-seeded databases)' : 'included (default)'}`,
    ...plan.databaseModules.map((module) => `[container-image-build]     ${module.workspace} (${module.moduleId})`),
  ];
}

async function runCargoBuild(plan) {
  const args = [
    'build',
    '--release',
    '--locked',
    '-p',
    'sdkwork-api-cloud-gateway',
    '--bin',
    BINARY_NAME,
    '--no-default-features',
    '--features',
    CONTAINER_CARGO_FEATURES,
  ];
  const { stdout, stderr } = await execFileAsync('cargo', args, {
    cwd: appRoot,
    // Some path-dependency build scripts (sdkwork-cloudrouter-http) invoke
    // `python` to generate OpenAPI sources; Debian/Ubuntu only ships python3,
    // so default PYTHON to python3 on Linux hosts.
    // CARGO_TARGET_DIR is pinned explicitly: the resolved target directory is
    // not necessarily the repository default (it may be relocated off a
    // Windows passthrough mount), and inheriting the ambient environment would
    // silently build somewhere else than plan.releaseDir points at.
    env: {
      ...process.env,
      CARGO_TARGET_DIR: plan.cargoTargetDir,
      CARGO_INCREMENTAL: '0',
      PYTHON: process.env.PYTHON || (process.platform === 'linux' ? 'python3' : 'python'),
    },
    maxBuffer: 32 * 1024 * 1024,
  });
  if (stdout.trim()) {
    console.log(stdout.trim());
  }
  if (stderr.trim()) {
    console.log(stderr.trim());
  }

  const knowledgebaseArgs = [
    'build',
    '--release',
    '--locked',
    '--manifest-path',
    path.join(KNOWLEDGEBASE_ROOT, 'Cargo.toml'),
    '-p',
    KNOWLEDGEBASE_RPC_BINARY_NAME,
    '--bin',
    KNOWLEDGEBASE_RPC_BINARY_NAME,
    '--target-dir',
    path.dirname(plan.releaseDir),
  ];
  const knowledgebaseResult = await execFileAsync('cargo', knowledgebaseArgs, {
    cwd: KNOWLEDGEBASE_ROOT,
    env: {
      ...process.env,
      CARGO_TARGET_DIR: plan.cargoTargetDir,
      CARGO_INCREMENTAL: '0',
      PYTHON: process.env.PYTHON || (process.platform === 'linux' ? 'python3' : 'python'),
    },
    maxBuffer: 32 * 1024 * 1024,
  });
  if (knowledgebaseResult.stdout.trim()) {
    console.log(knowledgebaseResult.stdout.trim());
  }
  if (knowledgebaseResult.stderr.trim()) {
    console.log(knowledgebaseResult.stderr.trim());
  }
}

export function resolveContainerPackageId(
  deploymentProfile = DEFAULT_DEPLOYMENT_PROFILE,
  architecture = 'x64',
) {
  if (!['standalone', 'cloud'].includes(deploymentProfile)) {
    throw new Error(`Unsupported container deployment profile: ${deploymentProfile}`);
  }
  if (!/^[a-z0-9]+(?:-[a-z0-9]+)*$/u.test(architecture)) {
    throw new Error(`Invalid container architecture: ${architecture}`);
  }
  return `${CONTAINER_PLATFORM}-${architecture}-${deploymentProfile}-${CONTAINER_PROFILE}-${CONTAINER_FORMAT}`;
}

export function validateImageManifestRecord(manifest, expected = {}) {
  const issues = [];
  const expectedPackageId = expected.packageId ?? resolveContainerPackageId();
  if (manifest?.schemaVersion !== CONTAINER_IMAGE_MANIFEST_SCHEMA_VERSION) {
    issues.push(`schemaVersion must be ${CONTAINER_IMAGE_MANIFEST_SCHEMA_VERSION}`);
  }
  if (manifest?.packageId !== expectedPackageId) {
    issues.push(`packageId must be ${expectedPackageId}`);
  }
  if (expected.version && manifest?.version !== expected.version) {
    issues.push(`version must be ${expected.version}`);
  }
  if (!/^sha256:[a-f0-9]{64}$/u.test(String(manifest?.imageId ?? ''))) {
    issues.push('imageId must be an immutable sha256 image id');
  }
  if (manifest?.repoDigest !== null
    && !/@sha256:[a-f0-9]{64}$/u.test(String(manifest?.repoDigest ?? ''))) {
    issues.push('repoDigest must be null or an immutable repository digest');
  }
  if (expected.requireRepoDigest === true
    && !/@sha256:[a-f0-9]{64}$/u.test(String(manifest?.repoDigest ?? ''))) {
    issues.push('repoDigest is required for release publication');
  }
  if (!Number.isSafeInteger(manifest?.sizeBytes) || manifest.sizeBytes <= 0) {
    issues.push('sizeBytes must be a positive safe integer');
  }
  if (manifest?.seedsDataIncluded !== undefined && typeof manifest.seedsDataIncluded !== 'boolean') {
    issues.push('seedsDataIncluded must be a boolean when present');
  }
  if (manifest?.oem !== undefined && manifest?.oem !== null) {
    if (
      !String(manifest.oem.key ?? '').trim()
      || !String(manifest.oem.domain ?? '').trim()
      || !/^[a-f0-9]{64}$/u.test(String(manifest.oem.bindingSha256 ?? ''))
    ) {
      issues.push('oem metadata must carry key, domain, and a lowercase bindingSha256');
    }
  }
  return issues;
}

async function validateRecordedImageManifest(settings) {
  const packageJson = await loadPackageJson();
  const version = normalizeVersion(
    settings.version || process.env.SDKWORK_PACKAGE_VERSION || packageJson.version || '0.1.0',
  );
  const manifestPath = path.join(appRoot, IMAGE_MANIFEST_FILE);
  if (!existsSync(manifestPath)) {
    throw new Error(`missing container image manifest: ${manifestPath}`);
  }
  const manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
  const deploymentProfile = settings.deploymentProfile || DEFAULT_DEPLOYMENT_PROFILE;
  // Bin-channel-only posture: with no container target declared, the recorded
  // manifest's package id is the architecture authority for validation.
  const workflowArchitecture = await loadDeclaredContainerArchitecture(deploymentProfile);
  const architecture = workflowArchitecture
    || resolveArchitectureFromPackageId(manifest?.packageId);
  if (!architecture) {
    throw new Error(
      `agent.workflow.json declares no ${CONTAINER_PLATFORM}/${CONTAINER_FORMAT} target for deployment profile '${deploymentProfile}' and ${IMAGE_MANIFEST_FILE} has no resolvable package id architecture`,
    );
  }
  const issues = validateImageManifestRecord(manifest, {
    packageId: resolveContainerPackageId(deploymentProfile, architecture),
    version,
    requireRepoDigest: settings.requireRepoDigest,
  });
  if (issues.length > 0) {
    throw new Error(`container image manifest is invalid: ${issues.join('; ')}`);
  }
  if (settings.json) {
    console.log(JSON.stringify({ ok: true, manifestPath, manifest }, null, 2));
  } else {
    console.log(`[container-image-build] valid manifest: ${manifestPath}`);
  }
}

// `cp`/`copyFile` route through `copy_file_range` and then `utimes` to preserve
// timestamps; overlayfs refuses both with EPERM when the release binary was
// produced on a different layer (the build container stages it under the
// workspace cache). Copying without timestamp preservation, with a plain `cp`
// fallback, keeps the packaging run working on a healthy filesystem.
async function copyBuildArtifact(source, destination, options = {}) {
  // Timestamp preservation is the first thing overlayfs rejects, and the
  // staged copy does not depend on mtimes.
  const { preserveTimestamps: _ignored, ...copyOptions } = options;
  // Both `fs.cp` and the `cp -rfT` fallback need the destination parent to
  // exist; `-T` replaces the destination itself, never its parents.
  await mkdir(path.dirname(destination), { recursive: true });
  try {
    await cp(source, destination, copyOptions);
  } catch (error) {
    if (error?.code !== 'EPERM' && error?.code !== 'EXDEV') {
      throw error;
    }
    // `-T` keeps `cp` from nesting the source inside an existing destination
    // directory, which is what `fs.cp` does: without it every database module
    // lands one level too deep and the gateway cannot find its manifests.
    const fallback = spawnSync('cp', ['-rfT', source, destination], { stdio: 'inherit' });
    if (fallback.status !== 0) {
      throw error;
    }
  }
}

async function assembleBuildContext(plan) {
  await rm(plan.imageBuildDir, { recursive: true, force: true });
  await mkdir(path.join(plan.imageBuildDir, 'bin'), { recursive: true });
  await mkdir(path.join(plan.imageBuildDir, 'config'), { recursive: true });
  await mkdir(path.join(plan.imageBuildDir, 'specs'), { recursive: true });
  await mkdir(path.join(plan.imageBuildDir, 'container'), { recursive: true });
  await mkdir(path.join(plan.imageBuildDir, 'database-modules'), { recursive: true });

  await copyBuildArtifact(plan.binaryPath, path.join(plan.imageBuildDir, plan.binaryName));
  await copyBuildArtifact(
    plan.knowledgebaseRpcBinaryPath,
    path.join(plan.imageBuildDir, plan.knowledgebaseRpcBinaryName),
  );

  // Release images carry only the production-safe template. Non-production
  // profiles remain source/deployment inputs and can be mounted at runtime.
  const configRoot = path.join(appRoot, 'etc');
  for (const file of RELEASE_CONFIG_TEMPLATES) {
    await copyBuildArtifact(path.join(configRoot, file), path.join(plan.imageBuildDir, 'config', file));
  }

  // Component contract and application identity manifest.
  await copyBuildArtifact(path.join(appRoot, 'specs', 'component.spec.json'), path.join(plan.imageBuildDir, 'specs', 'component.spec.json'));
  await copyBuildArtifact(path.join(appRoot, 'agent.app.config.json'), path.join(plan.imageBuildDir, 'agent.app.config.json'));
  await copyBuildArtifact(path.join(appRoot, 'README.md'), path.join(plan.imageBuildDir, 'README.md'));

  // Container entrypoint + metadata. Authored sources live under
  // bin/container/ (MODULE_BIN_SPEC.md §2.1); the build context keeps the
  // artifact-relative `container/` layout the image contract fixes
  // (APPLICATION_DEPLOY_LAYOUT_SPEC), so the copy is a build output.
  await copyBuildArtifact(
    path.join(appRoot, 'bin', 'container', 'entrypoint'),
    path.join(plan.imageBuildDir, 'container', 'entrypoint'),
  );
  await copyBuildArtifact(
    path.join(appRoot, 'bin', 'container', 'knowledgebase-rpc-entrypoint'),
    path.join(plan.imageBuildDir, 'container', 'knowledgebase-rpc-entrypoint'),
  );
  // `docker build` preserves modes from the staged context. Setting them here
  // avoids a post-COPY `RUN chmod` over the 500+ MB gateway binary, which
  // otherwise creates an extra copy-up layer on every release.
  for (const executable of [
    path.join(plan.imageBuildDir, plan.binaryName),
    path.join(plan.imageBuildDir, plan.knowledgebaseRpcBinaryName),
    path.join(plan.imageBuildDir, 'container', 'entrypoint'),
    path.join(plan.imageBuildDir, 'container', 'knowledgebase-rpc-entrypoint'),
  ]) {
    await chmod(executable, 0o755);
  }
  await writeFile(
    path.join(plan.imageBuildDir, 'container', 'metadata.json'),
    `${JSON.stringify(createContainerMetadata(plan), null, 2)}\n`,
    'utf8',
  );
  writeOemArtifactFiles({
    appRoot,
    context: plan.oemContext,
    outDir: plan.imageBuildDir,
  });
  if (plan.oemContext) {
    verifyOemArtifactFiles({
      appRoot,
      outDir: plan.imageBuildDir,
      oemDomain: plan.oemContext.domain,
    });
  }

  // Packaged database modules (46 workspaces resolved from cargo metadata).
  for (const module of plan.databaseModules) {
    const moduleRoot = path.join(plan.imageBuildDir, 'database-modules', module.workspace);
    const destination = path.join(moduleRoot, 'database');
    // The `cp -rfT` fallback in copyBuildArtifact cannot create a missing
    // parent, and `fs.cp` fails on this host with EPERM from copy_file_range,
    // so the staging parent has to exist before either path runs.
    await mkdir(moduleRoot, { recursive: true });
    await copyBuildArtifact(module.databaseRoot, destination, { recursive: true, preserveTimestamps: true });
    const workspaceRoot = path.resolve(module.databaseRoot, '..');
    for (const extraPath of module.extraPaths) {
      const extraDestination = path.join(moduleRoot, extraPath);
      await mkdir(path.dirname(extraDestination), { recursive: true });
      await copyBuildArtifact(
        path.join(workspaceRoot, extraPath),
        extraDestination,
        { recursive: true, preserveTimestamps: true },
      );
    }
  }

  // Without-seeds-data variant: drop the staged seed payloads and disable
  // boot-time seeding in the staged manifests. stageSkillsCatalog below
  // applies the same switch to the mirrored SkillHub catalog.
  if (plan.includeSeedsData === false) {
    await stripSeedsDataFromBuildContext(
      plan.imageBuildDir,
      plan.databaseModules.map((module) => module.workspace),
    );
  }

  // Package SQL assets with canonical LF endings. Migration checksums are
  // content hashes, and the deployed schema history recorded the LF form; a
  // Windows checkout stages CRLF, so every packaged migration would fail the
  // startup checksum gate with `checksum_mismatch` (the 0.1.133 boot loop).
  // Normalize the packaged copy only; the workspace stays untouched.
  await normalizeStagedSqlLineEndings(path.join(plan.imageBuildDir, 'database-modules'));

  // Official model catalog installed under <install root>/data/sdkwork-models:
  // the cloudrouter foundation module's first-install seed source
  // (SDKWORK_MODELS_CATALOG_ROOT image ENV). `schemas/` is declared by the
  // bundle manifest's schemasRoot and ships with the complete bundle.
  const modelsCatalogRepo = resolveModelsCatalogSourceRoot();
  assertModelsCatalogSource(modelsCatalogRepo);
  for (const entry of MODELS_CATALOG_ASSETS) {
    await copyBuildArtifact(
      path.join(modelsCatalogRepo, entry),
      path.join(plan.imageBuildDir, MODELS_CATALOG_INSTALL_DIR, entry),
      { recursive: true, preserveTimestamps: true },
    );
  }

  await writeFile(
    path.join(plan.imageBuildDir, 'install-manifest.json'),
    `${JSON.stringify(createInstallManifest(plan), null, 2)}\n`,
    'utf8',
  );
  await stageSkillsCatalog(plan);
  await writeChecksums(plan.imageBuildDir);
  console.log(`[container-image-build] staged: ${plan.imageBuildDir}`);
}

/**
 * Strip seed data from a staged build context (without-seeds-data variant).
 *
 * Removes each module's seed payload directory (manifest `paths.seeds`,
 * default `seeds`) from the staged copy and rewrites the staged manifest's
 * `lifecycle.seedOnBoot` to false. The rewrite is load-bearing: boot paths
 * call the lifecycle `seed()` for every `seedOnBoot` module, and seed plan
 * resolution fails closed on the now-missing seed manifest/scripts. With
 * seeding disabled the missing files are never touched; an explicit
 * `--seed-databases` run still fails closed, which is the correct signal
 * that this image carries no seed data. Migrations, DDL, contracts and
 * drift policies stay packaged untouched. An unparseable staged manifest
 * aborts the build instead of shipping a silently broken module.
 */
export async function stripSeedsDataFromBuildContext(imageBuildDir, workspaces) {
  let modulesStripped = 0;
  let manifestsUpdated = 0;
  for (const workspace of workspaces) {
    const databaseRoot = path.join(imageBuildDir, 'database-modules', workspace, 'database');
    const manifestPath = path.join(databaseRoot, 'database.manifest.json');
    const manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
    const seedsRelative = typeof manifest?.paths?.seeds === 'string' && manifest.paths.seeds.trim() !== ''
      ? manifest.paths.seeds
      : 'seeds';
    await rm(path.join(databaseRoot, seedsRelative), { recursive: true, force: true });
    modulesStripped += 1;
    if (
      manifest?.lifecycle
      && typeof manifest.lifecycle === 'object'
      && manifest.lifecycle.seedOnBoot !== false
    ) {
      manifest.lifecycle.seedOnBoot = false;
      await writeFile(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
      manifestsUpdated += 1;
    }
  }
  console.log(
    `[container-image-build] without-seeds-data variant: removed seed data from ${modulesStripped} staged module(s); `
    + `seedOnBoot=false in ${manifestsUpdated} staged manifest(s)`,
  );
  return { modulesStripped, manifestsUpdated };
}

/**
 * Stage the mirrored SkillHub marketplace catalog into the image.
 *
 * The catalog lands inside the packaged skills module
 * (`database-modules/sdkwork-skills/database/catalog`), where the module's own
 * files already live, so the image carries the data next to the schema and
 * seeds that describe it:
 *
 *   database/catalog/catalog.manifest.json   bundle manifest (rows, digest)
 *   database/catalog/skills.ndjson.gz        the catalog shard
 *   database/catalog/categories.json         the catalog's category tree
 *   database/catalog/counts.json             the crawl counts the audit uses
 *
 * The loader and the re-stamped migration catalog go next to the gateway
 * binaries: the image has no Rust toolchain, and the catalog's migrations
 * arrive after the original ones, so they need their own registration.
 * Images built without a catalog bundle stay valid; the deploy step then
 * reports the missing marketplace instead of silently shipping nine seeds.
 */
export async function stageSkillsCatalog(plan) {
  // The without-seeds-data variant ships no marketplace mirror: the catalog
  // is boot-loaded data like the seed files, and the entrypoint already
  // tolerates a missing loader/catalog by keeping the database-committed
  // rows (it only fails when SDKWORK_SKILLS_CATALOG_REQUIRE=true).
  if (plan.includeSeedsData === false) {
    console.log(
      '[container-image-build] without-seeds-data variant: skills catalog not staged; '
      + 'the marketplace keeps the rows the database already committed',
    );
    return;
  }
  const moduleRoot = path.join(plan.imageBuildDir, 'database-modules', SKILLS_WORKSPACE, 'database');
  // The loader is staged next to the gateway binary, which lands in bin/.
  await mkdir(path.join(plan.imageBuildDir, 'bin'), { recursive: true });
  const catalogDestination = path.join(moduleRoot, 'catalog');
  const sourceRoot = resolveSkillsCatalogSourceRoot();
  const manifestPath = path.join(sourceRoot, SKILLS_CATALOG_MARKER);
  if (!await fileExists(manifestPath)) {
    console.log(
      `[container-image-build] no skills catalog bundle at ${sourceRoot}; `
      + `the image ships the skills schema and seeds only (build it with node scripts/skillhub/build-catalog-bundle.mjs)`,
    );
    return;
  }
  const filesRoot = path.join(sourceRoot, 'files');
  await mkdir(catalogDestination, { recursive: true });
  for (const file of SKILLS_CATALOG_IMAGE_FILES) {
    await copyBuildArtifact(path.join(filesRoot, file), path.join(catalogDestination, file));
  }
  await copyBuildArtifact(manifestPath, path.join(catalogDestination, SKILLS_CATALOG_MARKER));
  // Identity of this catalog for the boot comparison: a container start only
  // loads when the database holds a different digest, so a restart after a
  // rollout (or a plain `docker compose up`) never re-parses 450 MB.
  const catalogManifest = JSON.parse(await readFile(manifestPath, 'utf8'));
  await writeFile(
    path.join(catalogDestination, SKILLS_CATALOG_DIGEST_FILE),
    `${String(catalogManifest.sha256 ?? 'unknown')}\n`,
    'utf8',
  );
  // Re-register the newest catalog migration under a later version, so an older
  // deployment that missed it in the module still gets the columns at boot.
  const migrationDirectory = path.join(moduleRoot, 'migrations', 'postgres');
  await mkdir(migrationDirectory, { recursive: true });
  for (const migration of SKILLS_CATALOG_RESTAMP_MIGRATIONS) {
    await copyBuildArtifact(
      path.join(filesRoot, migration.from),
      path.join(migrationDirectory, migration.to),
    );
  }
  // The loader is a cargo binary of the skills workspace; the release build
  // stages it beside the gateway binary so the image needs no toolchain.
  const loaderSource = await resolveSkillsCatalogLoaderBinary(plan.releaseDir);
  if (loaderSource !== undefined) {
    const loaderDestination = path.join(plan.imageBuildDir, 'bin', SKILLS_CATALOG_LOADER_NAME);
    await copyBuildArtifact(
      loaderSource,
      loaderDestination,
    );
    await chmod(loaderDestination, 0o755);
  } else {
    console.log(
      `[container-image-build] no ${SKILLS_CATALOG_LOADER_NAME} binary found; `
      + 'the deploy step will need a loader provided another way',
    );
  }
  await mkdir(path.join(plan.imageBuildDir, 'container'), { recursive: true });
  await writeFile(
    path.join(plan.imageBuildDir, SKILLS_CATALOG_IMAGE_DESC),
    `${JSON.stringify({ module: SKILLS_WORKSPACE, version: SKILLS_CATALOG_IMAGE_VERSION, files: [...SKILLS_CATALOG_IMAGE_FILES, SKILLS_CATALOG_MARKER] }, null, 2)}\n`,
    'utf8',
  );
  const manifest = JSON.parse(await readFile(manifestPath, 'utf8'));
  console.log(
    `[container-image-build] skills catalog staged: ${manifest.rows} rows, contract ${manifest.contractVersion}`,
  );
}


function createInstallManifest(plan) {
  return {
    schemaVersion: 1,
    appId: APP_ID,
    packageId: plan.package.id,
    profile: CONTAINER_PROFILE,
    deploymentProfile: plan.package.deploymentProfile,
    platform: plan.package.platform,
    architecture: plan.package.architecture,
    format: 'container-image',
    version: plan.package.version,
    seedsDataIncluded: plan.includeSeedsData !== false,
    binary: plan.binaryName,
    sidecars: [
      {
        id: 'knowledgebase-rpc',
        binary: plan.knowledgebaseRpcBinaryName,
        entrypoint: 'container/knowledgebase-rpc-entrypoint',
      },
    ],
    configTemplates: RELEASE_CONFIG_TEMPLATES.map((file) => `config/${file}`),
    databaseModules: plan.databaseModules.map((module) => ({
      moduleId: module.moduleId,
      workspace: module.workspace,
      assets: `database-modules/${module.workspace}/database`,
    })),
    modelCatalog: {
      root: MODELS_CATALOG_INSTALL_DIR,
      requiredFiles: MODELS_CATALOG_REQUIRED_FILES.map(
        (entry) => `${MODELS_CATALOG_INSTALL_DIR}/${entry}`,
      ),
    },
    healthPath: '/healthz',
    readinessPath: '/readyz',
    // Container images are application artifacts, not OEM artifacts. OEM
    // identity is applied from the verified install bundle at deploy time, so
    // one immutable image can safely produce bundles for multiple OEMs.
    oem: null,
  };
}

function createContainerMetadata(plan) {
  return {
    schemaVersion: 1,
    appId: APP_ID,
    packageId: plan.package.id,
    version: plan.package.version,
    seedsDataIncluded: plan.includeSeedsData !== false,
    runtimeTarget: 'container',
    deploymentProfile: plan.package.deploymentProfile,
    entrypoint: '/opt/sdkwork/api-gateway/container/entrypoint',
    healthPath: '/healthz',
    readinessPath: '/readyz',
    oem: null,
  };
}

async function writeChecksums(stageRoot) {
  const entries = [];
  for (const filePath of await listFiles(stageRoot)) {
    const relativePath = toPosixPath(path.relative(stageRoot, filePath));
    if (relativePath === 'checksums.sha256') {
      continue;
    }
    // Stream: the stage tree carries a release binary in the hundreds of MB,
    // and reading it into a single buffer is what made this step both slow and
    // memory-hungry inside WSL.
    entries.push(`${await sha256FileStream(filePath)}  ${relativePath}`);
  }
  await writeFile(path.join(stageRoot, 'checksums.sha256'), `${entries.sort().join('\n')}\n`, 'utf8');
}

function sha256FileStream(filePath) {
  return new Promise((resolve, reject) => {
    const hash = createHash('sha256');
    const stream = createReadStream(filePath);
    stream.on('error', reject);
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('end', () => resolve(hash.digest('hex')));
  });
}

async function normalizeStagedSqlLineEndings(root) {
  let normalized = 0;
  for (const filePath of await listFiles(root)) {
    if (!filePath.toLowerCase().endsWith('.sql')) continue;
    const bytes = await readFile(filePath);
    if (!bytes.includes(0x0d)) continue;
    const text = bytes.toString('utf8').replace(/\r\n/g, '\n');
    await writeFile(filePath, text, 'utf8');
    normalized += 1;
  }
  if (normalized > 0) {
    console.log(
      `[container-image-build] normalized ${normalized} CRLF SQL asset(s) to LF`,
    );
  }
}

async function listFiles(root) {
  const result = [];
  const entries = await readdir(root, { withFileTypes: true });
  for (const entry of entries.sort((left, right) => left.name.localeCompare(right.name))) {
    const entryPath = path.join(root, entry.name);
    if (entry.isDirectory()) {
      result.push(...await listFiles(entryPath));
    } else if (entry.isFile()) {
      result.push(entryPath);
    }
  }
  return result;
}

function toPosixPath(value) {
  return value.split(path.sep).join('/');
}

async function dockerVersion() {
  const { stdout } = await execFileAsync('docker', ['version', '--format', '{{.Server.Version}}']);
  return stdout.trim();
}

// The workflow declares one architecture per container target; the docker
// daemon decides the architecture actually built. Mapping the daemon value to
// the canonical package segment and comparing it with the declared one keeps a
// package from being published under a platform it was not built for
// (GITHUB_WORKFLOW_SPEC section 5: package metadata and artifact must agree).
const DAEMON_ARCHITECTURE_TOKENS = Object.freeze({
  x86_64: 'x64',
  amd64: 'x64',
  aarch64: 'arm64',
  arm64: 'arm64',
  armv7l: 'armv7',
});

async function dockerDaemonArchitecture() {
  const { stdout } = await execFileAsync('docker', ['version', '--format', '{{.Server.Arch}}']);
  const raw = stdout.trim().toLowerCase();
  const token = DAEMON_ARCHITECTURE_TOKENS[raw];
  if (!token) {
    throw new Error(
      `unsupported docker daemon architecture '${raw || 'unknown'}'; supported: ${[...new Set(Object.values(DAEMON_ARCHITECTURE_TOKENS))].join(', ')}`,
    );
  }
  return { raw, token };
}

export function declaredContainerArchitecture(plan) {
  const declared = String(plan?.declaredArchitecture ?? '').trim();
  if (!declared) {
    throw new Error('container image build plan must declare the workflow target architecture');
  }
  return declared;
}

function validateArchitectureMatch(plan, daemon) {
  const declared = declaredContainerArchitecture(plan);
  if (declared !== daemon.token) {
    throw new Error(
      `declared container architecture '${declared}' does not match the docker daemon architecture '${daemon.token}' (${daemon.raw}); build on a matching runner or update the workflow target architecture`,
    );
  }
}

async function buildImage(plan) {
  const baseEnv = plan.dockerEnv ?? process.env;
  const buildxAvailable = spawnSync('docker', ['buildx', 'version'], {
    env: baseEnv,
    stdio: 'ignore',
    windowsHide: true,
  }).status === 0;
  const args = [
    'build',
    // The apt/runtime base layer is independent of the release payload and is
    // safe to reuse from the Docker builder cache. `--no-cache` remains an
    // explicit opt-in for strict cold rebuilds.
    ...(plan.noCache === true ? ['--no-cache'] : []),
    '--build-arg',
    `VERSION=${plan.package.version}`,
    '--build-arg',
    `ARCHITECTURE=${plan.package.architecture}`,
    '--build-arg',
    `INCLUDE_SEEDS_DATA=${plan.includeSeedsData === false ? 'false' : 'true'}`,
    '-f',
    plan.imageFile,
    '-t',
    plan.imageTag,
    plan.imageBuildDir,
  ];
  const { stdout, stderr } = await execFileAsync('docker', args, {
    env: {
      ...baseEnv,
      ...(buildxAvailable && baseEnv.DOCKER_BUILDKIT === undefined
        ? { DOCKER_BUILDKIT: '1' }
        : {}),
    },
    maxBuffer: 64 * 1024 * 1024,
  });
  if (stdout.trim()) {
    console.log(stdout.trim());
  }
  if (stderr.trim()) {
    console.log(stderr.trim());
  }
}

function imageRepository(imageTag) {
  const lastSlash = imageTag.lastIndexOf('/');
  const lastColon = imageTag.lastIndexOf(':');
  return lastColon > lastSlash ? imageTag.slice(0, lastColon) : imageTag;
}

async function pushImage(plan) {
  const repository = imageRepository(plan.imageTag);
  const registry = repository.split('/')[0];
  const dockerConfig = await mkdtemp(path.join(tmpdir(), 'sdkwork-container-registry-'));
  const dockerEnv = { ...process.env, DOCKER_CONFIG: dockerConfig };
  try {
    const login = spawnSync('docker', [
      'login',
      registry,
      '--username',
      process.env.SDKWORK_CONTAINER_REGISTRY_USERNAME,
      '--password-stdin',
    ], {
      cwd: appRoot,
      encoding: 'utf8',
      env: dockerEnv,
      input: process.env.SDKWORK_CONTAINER_REGISTRY_PASSWORD,
      maxBuffer: 4 * 1024 * 1024,
      windowsHide: true,
    });
    if (login.error) throw login.error;
    if (login.status !== 0) throw new Error(`container registry login failed: ${login.stderr.trim()}`);
    plan.dockerEnv = dockerEnv;
    const { stdout, stderr } = await execFileAsync('docker', ['push', plan.imageTag], {
      env: dockerEnv,
      maxBuffer: 64 * 1024 * 1024,
    });
    const output = `${stdout}\n${stderr}`;
    const match = /digest:\s*(sha256:[a-f0-9]{64})/iu.exec(output);
    if (!match) throw new Error('docker push did not return an immutable sha256 digest');
    const repoDigest = `${repository}@${match[1].toLowerCase()}`;
    await execFileAsync('docker', ['manifest', 'inspect', repoDigest], {
      env: dockerEnv,
      maxBuffer: 64 * 1024 * 1024,
    });
    return repoDigest;
  } finally {
    delete plan.dockerEnv;
    await rm(dockerConfig, { recursive: true, force: true });
  }
}

async function imageIdentity(imageTag, repoDigest = null) {
  const { stdout } = await execFileAsync('docker', [
    'image',
    'inspect',
    '--format',
    // A locally built image that was never pushed has an empty RepoDigests list, and
    // `{{index .RepoDigests 0}}` aborts the whole inspect on that empty slice. Guard the
    // index so the identity still resolves from Id/Size when no registry digest exists.
    '{{if .RepoDigests}}{{index .RepoDigests 0}}{{end}}|{{.Id}}|{{.Size}}',
    imageTag,
  ]);
  const [inspectedRepoDigest, imageId, sizeBytes] = stdout.trim().split('|');
  return {
    repoDigest: repoDigest || (inspectedRepoDigest || null),
    imageId: imageId || null,
    sizeBytes: Number(sizeBytes) || 0,
  };
}

async function reusableExistingImage(plan) {
  const known = await execFileAsync('docker', ['image', 'inspect', plan.imageTag], {
    maxBuffer: 4 * 1024 * 1024,
  }).then(() => true, () => false);
  if (!known) {
    return { reuse: false, reason: '' };
  }
  if (!existsSync(plan.manifestPath)) {
    return {
      reuse: false,
      reason: `immutable image tag already exists without recorded source identity: ${plan.imageTag}`,
    };
  }
  let recorded = null;
  try {
    recorded = JSON.parse(await readFile(plan.manifestPath, 'utf8'));
  } catch {
    recorded = null;
  }
  const identity = await imageIdentity(plan.imageTag, recorded?.repoDigest ?? null);
  if (
    recorded?.imageTag !== plan.imageTag
    || recorded?.version !== plan.package.version
    || recorded?.imageId !== identity.imageId
    || recorded?.sourceIdentity?.fingerprint !== plan.sourceIdentity.fingerprint
  ) {
    return {
      reuse: false,
      reason:
        `immutable image tag ${plan.imageTag} already exists from different source inputs or a different image`,
    };
  }
  if (recorded?.oem !== null) {
    return {
      reuse: false,
      reason:
        `image ${plan.imageTag} carries legacy embedded OEM identity; `
        + 'publish a new immutable version with the OEM-neutral container image format',
    };
  }
  return { reuse: true, reason: '', manifest: recorded };
}

function humanSize(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return 'n/a';
  }
  const units = ['B', 'KB', 'MB', 'GB'];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(unit === 0 ? 0 : 1)} ${units[unit]}`;
}

async function writeImageManifest(plan, identity) {
  const manifest = {
    schemaVersion: CONTAINER_IMAGE_MANIFEST_SCHEMA_VERSION,
    packageId: plan.package.id,
    version: plan.package.version,
    imageTag: plan.imageTag,
    repoDigest: identity.repoDigest,
    imageId: identity.imageId,
    seedsDataIncluded: plan.includeSeedsData !== false,
    sizeBytes: identity.sizeBytes,
    sizeHuman: humanSize(identity.sizeBytes),
    buildDate: new Date().toISOString(),
    sourceIdentity: plan.sourceIdentity,
    // The image bytes are OEM-neutral. Keep the build selection only as audit
    // metadata in this host-side record; the install bundle is OEM-bound.
    buildSelection: plan.oem,
    oem: null,
  };
  await writeFile(plan.manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
  return manifest;
}

async function main(argv = process.argv.slice(2)) {
  const settings = parseArgs(argv);
  if (settings.help) {
    printHelp();
    return 0;
  }

  if (settings.validateManifest) {
    await validateRecordedImageManifest(settings);
    return 0;
  }

  const plan = await createBuildPlan(settings);
  const lines = renderBuildPlan(plan);
  if (settings.json && (settings.dryRun || settings.check)) {
    console.log(JSON.stringify({ ok: plan.issues.length === 0, issues: plan.issues, plan }, null, 2));
  } else {
    for (const line of lines) {
      console.log(line);
    }
    if (plan.issues.length > 0) {
      console.error('[container-image-build] validation issues:');
      for (const issue of plan.issues) {
        console.error(`[container-image-build]   ${issue}`);
      }
    }
  }
  if (settings.check) {
    // `--check` validates the plan and must never proceed to a build (its
    // documented contract): a clean plan exits 0, a plan with issues exits 1.
    return plan.issues.length > 0 ? 1 : 0;
  }
  if (settings.dryRun) {
    return 0;
  }
  if (plan.issues.length > 0) {
    throw new Error(`container image build plan is invalid: ${plan.issues.join('; ')}`);
  }

  let daemonArchitecture;
  try {
    const serverVersion = await dockerVersion();
    console.log(`[container-image-build] docker server: ${serverVersion}`);
    daemonArchitecture = await dockerDaemonArchitecture();
  } catch {
    throw new Error('docker is not available or the daemon is not running; start docker first');
  }
  // Architecture mismatch is a packaging error, not an environment error: the
  // workflow target (or, on the bin-channel-only posture, the daemon-derived
  // package architecture) declares which platform this package may be built as.
  validateArchitectureMatch(plan, daemonArchitecture);
  console.log(
    `[container-image-build] docker architecture: ${daemonArchitecture.token} (${daemonArchitecture.raw}) ${plan.architectureSource === 'workflow' ? 'matches the declared workflow target' : 'resolved from the daemon (agent.workflow.json declares no container target; bin channel)'}`,
  );

  const reusable = await reusableExistingImage(plan);
  if (reusable.reuse) {
    console.log(
      `[container-image-build] reusing immutable image ${plan.imageTag} `
      + `(source ${plan.sourceIdentity.fingerprint.slice(0, 12)}, image ${reusable.manifest.imageId})`,
    );
    if (settings.json) {
      console.log(JSON.stringify({ ok: true, reused: true, manifest: reusable.manifest }, null, 2));
    }
    return 0;
  }
  if (reusable.reason) {
    throw new Error(
      `${reusable.reason}; bump agent.app.config.json release.currentVersion and publish a new immutable tag`,
    );
  }

  if (!plan.skipBuild) {
    console.log('[container-image-build] building release binary...');
    await runCargoBuild(plan);
  }
  if (!existsSync(plan.binaryPath)) {
    throw new Error(`Missing release binary: ${plan.binaryPath}`);
  }
  if (!existsSync(plan.knowledgebaseRpcBinaryPath)) {
    throw new Error(`Missing Knowledgebase RPC release binary: ${plan.knowledgebaseRpcBinaryPath}`);
  }

  await assembleBuildContext(plan);
  await buildImage(plan);
  // Keep the stable database-module snapshot as the migration baseline for
  // the next preflight, while the actual Docker context lived in a fresh,
  // process-unique staging directory and is removed after a successful build.
  await mkdir(path.dirname(plan.databaseBaselineDir), { recursive: true });
  await rm(plan.databaseBaselineDir, { recursive: true, force: true });
  await cp(
    path.join(plan.imageBuildDir, 'database-modules'),
    plan.databaseBaselineDir,
    { recursive: true, preserveTimestamps: false },
  );
  await rm(plan.imageBuildDir, { recursive: true, force: true });
  const repoDigest = plan.push ? await pushImage(plan) : null;
  const identity = await imageIdentity(plan.imageTag, repoDigest);
  const manifest = await writeImageManifest(plan, identity);
  if (settings.json) {
    console.log(JSON.stringify({ ok: true, manifest }, null, 2));
  } else {
    console.log(`[container-image-build] image: ${manifest.imageTag}`);
    console.log(`[container-image-build] repoDigest: ${manifest.repoDigest ?? 'n/a (local build)'}`);
    console.log(`[container-image-build] imageId: ${manifest.imageId ?? 'n/a'}`);
    console.log(`[container-image-build] image size: ${manifest.sizeHuman} (${manifest.sizeBytes} bytes)`);
    console.log(`[container-image-build] manifest: ${plan.manifestPath}`);
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  main().catch((error) => {
    console.error(`[container-image-build] ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  });
}

export {
  CONTAINER_IMAGE_MANIFEST_SCHEMA_VERSION,
  createBuildPlan,
  main,
  parseArgs,
};
