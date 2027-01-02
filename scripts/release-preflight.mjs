#!/usr/bin/env node
/**
 * Fast, fail-closed release preflight for sdkwork-api-cloud-gateway.
 *
 * This is the pre-packaging gate, intentionally separated from the heavier
 * merge-ready `pnpm check` / `pnpm verify` suites:
 *   1. validate the selected OEM and canonical Cargo target directory;
 *   2. resolve the exact locked Cargo graph and database-module inventory;
 *   3. ensure gateway and build-input repositories are current and clean;
 *   4. validate database migration/baseline assets and reject retroactive
 *      edits or deletions against the previous staged build;
 *   5. run Node-only contract/schema gates and fast unit tests.
 *
 * Full Rust `cargo test --workspace`, clippy, and multi-feature Cargo checks
 * remain merge/deploy gates; they are deliberately not run here.
 */

import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import {
  accessSync,
  constants as fsConstants,
  existsSync,
  readFileSync,
  readdirSync,
} from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

import {
  describeCargoBuildTargetDir,
  normalizeOemDomain,
  resolveCargoBuildTargetDir,
} from './cargo-build-target.mjs';
import { resolveOemReleaseContext } from './oem-release-context.mjs';
import { SKILLS_CATALOG_RESTAMP_MIGRATIONS } from './build-api-cloud-gateway-container.mjs';
import {
  CONTAINER_DATABASE_ASSET_METADATA_ARGS,
  resolveDatabaseAssetModulesFromMetadata,
} from './package-server.mjs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const appRoot = path.resolve(__dirname, '..');
const APP_ID = 'sdkwork-api-cloud-gateway';
const MAX_OUTPUT_TAIL = 16 * 1024;
const MIGRATION_NAME = /^(\d{4,})_[A-Za-z0-9_]+\.(up|down)\.sql$/u;
const STAGED_SYNTHETIC_MIGRATIONS = new Set(
  SKILLS_CATALOG_RESTAMP_MIGRATIONS.map(
    (migration) => `sdkwork-skills/migrations/postgres/${migration.to}`,
  ),
);
const BASELINE_STRATEGIES = new Set([
  'migrations-only',
  'baseline-plus-migrations',
  'baseline-only-dev',
]);
const BUILD_INPUT_PATHS = Object.freeze([
  'Cargo.toml',
  'Cargo.lock',
  'crates',
  'services',
  'packages',
  'database',
  'apis',
  'iam',
  'sdkwork-models.json',
  'models',
  'overlays',
  'schemas',
]);
const NODE_TEST_FILES = Object.freeze([
  'scripts/check-gateway-api-closure.test.mjs',
  'scripts/deployment-contract.test.mjs',
  'scripts/package-server.test.mjs',
  'scripts/cargo-build-target.test.mjs',
  'scripts/linux-build-prerequisites.test.mjs',
  'scripts/cors-allowed-origins.test.mjs',
  'scripts/container-without-seeds-data.test.mjs',
  'scripts/skills-catalog-staging.test.mjs',
  'scripts/release-preflight.test.mjs',
  'scripts/release-package-container.test.mjs',
  'scripts/release-source-identity.test.mjs',
  'scripts/oem-release.test.mjs',
  'scripts/oem-release-context.test.mjs',
  'scripts/dev/sdkwork-api-cloud-gateway-dev-cargo-env.test.mjs',
  'scripts/dev/sdkwork-api-cloud-gateway-dev-env.test.mjs',
  'scripts/dev/sdkwork-api-cloud-gateway-source-config.test.mjs',
  'scripts/dev/sdkwork-api-cloud-gateway-database-bootstrap-standard.test.mjs',
]);
const CONTRACT_GATES = Object.freeze([
  ['standards', 'pnpm', ['run', 'check:standards']],
  ['topology', 'pnpm', ['run', 'topology:validate']],
  ['gateway-api-closure', 'pnpm', ['run', 'gateway:api:validate']],
  ['database-pool', 'pnpm', ['run', 'db:pool:validate']],
  ['model-catalog-assets', 'pnpm', ['run', 'check:model-catalog-assets']],
  ['cors-carriers', 'pnpm', ['run', 'check:cors-carriers']],
  ['cors-standard', 'pnpm', ['run', 'check:cors-standard']],
  ['brand-domains', 'node', ['../sdkwork-specs/tools/check-brand-domains.mjs', '--root', '.']],
  ['workflow', 'pnpm', ['run', 'workflow:validate']],
  ['api-operation-patterns', 'node', ['../sdkwork-specs/tools/check-api-operation-patterns.mjs', '--root', '.']],
  ['api-response-envelope', 'node', ['../sdkwork-specs/tools/check-api-response-envelope.mjs', '--root', '.']],
  ['dependency-list', 'node', ['../sdkwork-specs/tools/check-dependency-list-completeness.mjs', '--root', '.']],
  ['rust-format', 'cargo', ['fmt', '--', '--check']],
]);

function nowMs() {
  return Number(process.hrtime.bigint() / 1_000_000n);
}

function tail(text, limit = MAX_OUTPUT_TAIL) {
  const value = String(text ?? '');
  return value.length <= limit ? value : value.slice(-limit);
}

function readJson(filePath) {
  return JSON.parse(readFileSync(filePath, 'utf8').replace(/^\uFEFF/u, ''));
}

function sha256Text(text) {
  return createHash('sha256').update(text, 'utf8').digest('hex');
}

function normalizeLf(text) {
  return text.replace(/\r\n/gu, '\n');
}

function normalizeDatabaseSnapshotSource(key, source) {
  let normalized = normalizeLf(source);
  if (!key.includes('/ddl/baseline/')) return normalized;

  // A folded baseline whose section separators were accidentally emitted as
  // the two-character sequence `\n` is syntactically invalid SQL. Repairing
  // those separators into real newlines changes no DDL or execution order, so
  // compare the repaired form against the current baseline while still
  // surfacing any statement-level difference below.
  if (normalized.includes('\\n\\n-- folded migration:')) {
    normalized = normalized.replaceAll('\\n', '\n');
  }

  // DATABASE_FRAMEWORK_SPEC requires source-less folded baseline sections to
  // be relabelled as legacy baseline blocks without changing their DDL or
  // execution order. Treat both provenance comments as the same bootstrap
  // content so the release diff still detects schema changes without failing
  // on that standards-mandated relabel.
  const identicalBaseline = normalized.replace(
    /^-- (?:folded migration|baseline legacy block):.*$/gmu,
    '-- baseline legacy block',
  );

  // A baseline folded from a table-owned CHECK constraint may add the table
  // identity to an existing conname guard. PostgreSQL constraint names are not
  // database-global, so the guard is bootstrap hardening rather than a schema
  // change. Ignore it only when the convention proves the table owns the name.
  return identicalBaseline.replace(
    /WHERE conname = '([a-z0-9_]+)' AND conrelid = '([a-z0-9_]+)'::regclass/gu,
    (match, constraintName, tableName) => (
      constraintName.startsWith(`chk_${tableName}_`)
        ? `WHERE conname = '${constraintName}'`
        : match
    ),
  );
}

function parseArgs(argv = process.argv.slice(2)) {
  const settings = {
    allowDirty: false,
    allowUnpushed: false,
    buildContainer: '',
    dbBaseline: '',
    help: false,
    json: false,
    oemDomain: String(process.env.SDKWORK_OEM_DOMAIN ?? '').trim(),
    verbose: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (arg === '--') continue;
    switch (arg) {
      case '--oem-domain':
        settings.oemDomain = argv[++index] ?? '';
        break;
      case '--db-baseline':
        settings.dbBaseline = argv[++index] ?? '';
        break;
      case '--build-container':
        settings.buildContainer = argv[++index] ?? '';
        break;
      case '--allow-dirty':
        settings.allowDirty = true;
        break;
      case '--allow-unpushed':
        settings.allowUnpushed = true;
        break;
      case '--json':
        settings.json = true;
        break;
      case '--verbose':
        settings.verbose = true;
        break;
      case '-h':
      case '--help':
        settings.help = true;
        break;
      default:
        throw new Error(`unsupported option: ${arg}`);
    }
  }
  if (settings.oemDomain) {
    settings.oemDomain = normalizeOemDomain(settings.oemDomain);
  }
  return settings;
}

function printHelp() {
  console.log(`Usage: node scripts/release-preflight.mjs [options]

Fast, read-only preflight for a gateway container release.

Options:
  --oem-domain <domain>  Explicit OEM domain (required for OEM-hosting roots)
  --db-baseline <dir>    Previous database-modules directory for migration diff
                         (default: dist/container-image-build/database-modules)
  --build-container <img> Image build runs in this Linux toolchain container; skip
                         host-side writability checks for the canonical OEM cache
  --allow-dirty          Report dirty build inputs as warnings (local checks only)
  --allow-unpushed       Do not fail when gateway HEAD is ahead of origin/main
  --json                 Print machine-readable results
  --verbose              Print captured output from passing gates
  -h, --help             Show this help`);
}

function runProcess(command, args, { cwd = appRoot, env = process.env, timeoutMs = 300_000 } = {}) {
  const started = nowMs();
  const result = spawnSync(command, args, {
    cwd,
    env,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
    timeout: timeoutMs,
    windowsHide: true,
  });
  return {
    status: typeof result.status === 'number' ? result.status : 1,
    stdout: result.stdout ?? '',
    stderr: result.stderr ?? '',
    error: result.error,
    durationMs: nowMs() - started,
  };
}

function resolveOemSelection(settings) {
  const catalogPath = path.join(appRoot, 'etc', 'oem', 'oem.catalog.json');
  let domain = settings.oemDomain;
  if (!domain && existsSync(catalogPath)) {
    throw new Error('OEM hosting is enabled; pass --oem-domain <domain> (for example birdcoder.com)');
  }
  if (!domain) {
    return { domain: '', cargoTarget: resolveCargoBuildTargetDir({ appRoot, appId: APP_ID }) };
  }
  domain = normalizeOemDomain(domain);
  const cargoTarget = resolveCargoBuildTargetDir({
    appRoot,
    appId: APP_ID,
    env: { ...process.env, SDKWORK_OEM_DOMAIN: domain },
  });
  if (settings.buildContainer) {
    // The actual Cargo build runs in the toolchain container, which maps the
    // canonical /home/<domain>/cargo-target to a host bind or OEM-named Docker
    // volume. This host preflight only runs metadata/fmt/Node gates and must
    // not reject an otherwise valid container-only cache path.
    return { domain, cargoTarget };
  }
  const parent = path.dirname(cargoTarget.targetDir);
  try {
    if (existsSync(cargoTarget.targetDir)) {
      accessSync(cargoTarget.targetDir, fsConstants.W_OK);
    } else if (existsSync(parent)) {
      accessSync(parent, fsConstants.W_OK);
    } else {
      throw new Error(`parent directory does not exist: ${parent}`);
    }
  } catch (error) {
    throw new Error(
      `OEM Cargo target is not writable (${cargoTarget.targetDir}): ${error instanceof Error ? error.message : String(error)}`,
    );
  }
  return { domain, cargoTarget };
}

function findGitHubRoot(repoRoot) {
  return existsSync(path.join(repoRoot, '.git'));
}

function buildInputRepositories(appRootPath, metadata) {
  const workspaceParent = path.dirname(appRootPath);
  const gatewayName = path.basename(appRootPath);
  const repos = new Set();
  for (const pkg of metadata?.packages ?? []) {
    if (pkg.source !== null || typeof pkg.manifest_path !== 'string') continue;
    const manifestPath = path.resolve(pkg.manifest_path);
    if (!manifestPath.startsWith(`${workspaceParent}${path.sep}`)) continue;
    const first = path.relative(workspaceParent, manifestPath).split(path.sep)[0];
    if (!first || first === gatewayName) continue;
    const repoRoot = path.join(workspaceParent, first);
    if (findGitHubRoot(repoRoot)) repos.add(repoRoot);
  }
  for (const sibling of ['sdkwork-knowledgebase', 'sdkwork-models', 'sdkwork-skills']) {
    const repoRoot = path.join(workspaceParent, sibling);
    if (findGitHubRoot(repoRoot)) repos.add(repoRoot);
  }
  return [...repos].sort();
}

function runGit(repoRoot, args) {
  return runProcess('git', ['-C', repoRoot, ...args], { timeoutMs: 60_000 });
}

function buildInputPathspec(repoRoot) {
  return BUILD_INPUT_PATHS
    .filter((relative) => existsSync(path.join(repoRoot, relative)))
    .sort();
}

function summarizeGitState(repoRoot, { isGateway, allowDirty, allowUnpushed }) {
  const issues = [];
  const warnings = [];
  const name = path.basename(repoRoot);
  const headResult = runGit(repoRoot, ['rev-parse', 'HEAD']);
  const head = headResult.status === 0 ? headResult.stdout.trim() : '';
  if (!head) {
    issues.push(`${name}: cannot resolve git HEAD`);
    return { name, repoRoot, head, branch: '', ahead: 0, behind: 0, dirty: [], issues, warnings };
  }
  const branchResult = runGit(repoRoot, ['branch', '--show-current']);
  const branch = branchResult.status === 0 ? branchResult.stdout.trim() : '';
  if (isGateway && branch !== 'main') {
    const message = `${name}: branch is '${branch || 'detached'}', expected 'main'`;
    (allowDirty ? warnings : issues).push(message);
  }

  const statusArgs = ['status', '--porcelain', '--untracked-files=normal'];
  if (!isGateway) {
    const pathspec = buildInputPathspec(repoRoot);
    if (pathspec.length > 0) statusArgs.push('--', ...pathspec);
  }
  const statusResult = runGit(repoRoot, statusArgs);
  const dirty = statusResult.status === 0
    ? statusResult.stdout.split(/\r?\n/u).filter(Boolean)
    : [];
  if (dirty.length > 0) {
    const preview = dirty.slice(0, 8).join('; ');
    const suffix = dirty.length > 8 ? `; ... (+${dirty.length - 8})` : '';
    const message = `${name}: dirty build inputs: ${preview}${suffix}`;
    (allowDirty ? warnings : issues).push(message);
  }

  let ahead = 0;
  let behind = 0;
  const originRef = runGit(repoRoot, ['rev-parse', '--verify', 'refs/remotes/origin/main']);
  if (originRef.status === 0) {
    const countResult = runGit(repoRoot, ['rev-list', '--left-right', '--count', 'HEAD...refs/remotes/origin/main']);
    if (countResult.status === 0) {
      const [left, right] = countResult.stdout.trim().split(/\s+/u).map((value) => Number.parseInt(value, 10) || 0);
      ahead = left;
      behind = right;
      if (behind > 0) {
        issues.push(`${name}: behind origin/main by ${behind} commit(s); pull or merge latest code first`);
      }
      if (ahead > 0) {
        const message = `${name}: ahead of origin/main by ${ahead} commit(s)`;
        if (isGateway && !allowUnpushed) {
          issues.push(`${message}; commit and push before packaging (or pass --allow-unpushed for a local check)`);
        } else {
          warnings.push(message);
        }
      }
    }
  } else {
    warnings.push(`${name}: origin/main tracking ref is unavailable; remote freshness was not checked`);
  }

  return { name, repoRoot, head, branch, ahead, behind, dirty, issues, warnings };
}

function checkCodeInputs({ appRootPath, metadata, settings }) {
  const results = [];
  const gatewayState = summarizeGitState(appRootPath, {
    isGateway: true,
    allowDirty: settings.allowDirty,
    allowUnpushed: settings.allowUnpushed,
  });
  results.push(gatewayState);
  for (const repoRoot of buildInputRepositories(appRootPath, metadata)) {
    results.push(summarizeGitState(repoRoot, {
      isGateway: false,
      allowDirty: settings.allowDirty,
      allowUnpushed: true,
    }));
  }
  const issues = results.flatMap((entry) => entry.issues);
  const warnings = results.flatMap((entry) => entry.warnings);
  return { results, issues, warnings };
}

function listFilesRecursive(directory, suffix) {
  if (!existsSync(directory)) return [];
  const files = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const absolute = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...listFilesRecursive(absolute, suffix));
    } else if (entry.isFile() && (!suffix || entry.name.endsWith(suffix))) {
      files.push(absolute);
    }
  }
  return files.sort();
}

function addSqlSnapshot(snapshot, workspace, databaseRoot, sectionDir, issues) {
  if (!existsSync(sectionDir)) return 0;
  let count = 0;
  for (const filePath of listFilesRecursive(sectionDir, '.sql')) {
    const relative = path.relative(databaseRoot, filePath).split(path.sep).join('/');
    const key = `${workspace}/${relative}`;
    if (STAGED_SYNTHETIC_MIGRATIONS.has(key)) continue;
    count += 1;
    const source = readFileSync(filePath, 'utf8');
    if (source.includes('\r')) {
      issues.push(`${workspace}: CRLF detected in ${relative}; normalize to LF before packaging`);
    }
    if (!source.trim()) {
      issues.push(`${workspace}: empty SQL asset ${relative}`);
    }
    snapshot.set(key, sha256Text(normalizeDatabaseSnapshotSource(key, source)));
  }
  return count;
}

function nestedModuleMigrationDirs(databaseRoot, migrationsRelative = 'migrations') {
  const modulesRoot = path.join(databaseRoot, 'modules');
  if (!existsSync(modulesRoot)) return [];
  return readdirSync(modulesRoot, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => path.join(modulesRoot, entry.name, migrationsRelative, 'postgres'))
    .filter((dir) => existsSync(dir))
    .sort();
}

function validateDatabaseAssets(databaseModules) {
  const issues = [];
  const warnings = [];
  const snapshot = new Map();
  const moduleIds = new Map();
  let migrationCount = 0;
  let baselineCount = 0;

  for (const module of databaseModules) {
    const manifestPath = path.join(module.databaseRoot, 'database.manifest.json');
    if (!existsSync(manifestPath)) {
      issues.push(`${module.workspace}: missing ${manifestPath}`);
      continue;
    }
    let manifest;
    try {
      manifest = readJson(manifestPath);
    } catch (error) {
      issues.push(`${module.workspace}: invalid database.manifest.json (${error instanceof Error ? error.message : String(error)})`);
      continue;
    }
    if (manifest.schemaVersion !== 2) {
      issues.push(`${module.workspace}: database.manifest.json schemaVersion must be 2`);
    }
    if (manifest.kind !== 'sdkwork.database.module') {
      issues.push(`${module.workspace}: database.manifest.json kind must be sdkwork.database.module`);
    }
    if (manifest.databaseRole !== 'authoritative-server') {
      issues.push(`${module.workspace}: databaseRole must be authoritative-server`);
    }
    if (!Array.isArray(manifest.engines) || !manifest.engines.includes('postgres')) {
      issues.push(`${module.workspace}: engines must include postgres`);
    }
    if (!BASELINE_STRATEGIES.has(manifest.baselineStrategy)) {
      issues.push(`${module.workspace}: invalid baselineStrategy '${manifest.baselineStrategy ?? ''}'`);
    }
    if (typeof manifest.moduleId !== 'string' || !manifest.moduleId.trim()) {
      issues.push(`${module.workspace}: moduleId must be non-empty`);
    } else if (moduleIds.has(manifest.moduleId)) {
      issues.push(`${module.workspace}: duplicate moduleId '${manifest.moduleId}' (also ${moduleIds.get(manifest.moduleId)})`);
    } else {
      moduleIds.set(manifest.moduleId, module.workspace);
    }

    const workspaceRoot = path.resolve(module.databaseRoot, '..');
    const oemDir = path.join(workspaceRoot, 'etc', 'oem');
    if (existsSync(oemDir)) {
      const oemCatalog = path.join(oemDir, 'oem.catalog.json');
      if (!existsSync(oemCatalog)) {
        issues.push(`${module.workspace}: etc/oem must contain oem.catalog.json`);
      }
      if (!Array.isArray(module.extraPaths) || !module.extraPaths.includes('etc/oem')) {
        issues.push(`${module.workspace}: packaged database module must include etc/oem beside database/`);
      }
    }

    const baselineDir = path.join(module.databaseRoot, 'ddl', 'baseline', 'postgres');
    const baselineFiles = listFilesRecursive(baselineDir, '.sql');
    if (baselineFiles.length === 0) {
      issues.push(`${module.workspace}: ddl/baseline/postgres has no SQL baseline`);
    }
    baselineCount += addSqlSnapshot(snapshot, module.workspace, module.databaseRoot, baselineDir, issues);

    const migrationsRelative = typeof manifest.paths?.migrations === 'string' && manifest.paths.migrations.trim()
      ? manifest.paths.migrations.trim()
      : 'migrations';
    const migrationDir = path.join(module.databaseRoot, migrationsRelative, 'postgres');
    const migrationFiles = listFilesRecursive(migrationDir, '.sql');
    const migrationParts = new Map();
    for (const filePath of migrationFiles) {
      const base = path.basename(filePath);
      const match = MIGRATION_NAME.exec(base);
      if (!match) {
        issues.push(`${module.workspace}: invalid migration file name '${base}'`);
        continue;
      }
      const key = base.replace(/\.(up|down)\.sql$/u, '');
      const side = match[2];
      const parts = migrationParts.get(key) ?? { up: 0, down: 0 };
      parts[side] += 1;
      migrationParts.set(key, parts);
      if (parts[side] > 1) {
        issues.push(`${module.workspace}: duplicate ${side} migration '${base}'`);
      }
    }
    for (const [key, parts] of migrationParts) {
      if (parts.down > 0 && parts.up === 0) {
        issues.push(`${module.workspace}: down migration '${key}' has no matching .up.sql`);
      }
    }
    migrationCount += addSqlSnapshot(snapshot, module.workspace, module.databaseRoot, migrationDir, issues);
    for (const nestedDir of nestedModuleMigrationDirs(module.databaseRoot, migrationsRelative)) {
      migrationCount += addSqlSnapshot(
        snapshot,
        module.workspace,
        module.databaseRoot,
        nestedDir,
        issues,
      );
    }
  }

  if (databaseModules.length === 0) {
    issues.push('no database modules were resolved from the production assembly closure');
  }
  return {
    issues,
    warnings,
    snapshot,
    summary: {
      moduleCount: databaseModules.length,
      baselineFiles: baselineCount,
      migrationFiles: migrationCount,
      snapshotFiles: snapshot.size,
    },
  };
}

function resolveBaselineRoot(settings, appRootPath) {
  const defaultRoot = path.join(appRootPath, 'dist', 'container-image-build', 'database-modules');
  if (settings.dbBaseline) {
    return {
      root: path.resolve(appRootPath, settings.dbBaseline),
      source: 'argument',
      explicit: true,
    };
  }
  if (existsSync(defaultRoot)) {
    return {
      root: defaultRoot,
      source: 'previous staged build',
      explicit: false,
    };
  }
  return { root: defaultRoot, source: 'unavailable', explicit: false };
}

function baselineModuleRoot(root, workspace) {
  for (const candidate of [
    path.join(root, workspace, 'database'),
    path.join(root, workspace),
    path.join(root, 'database-modules', workspace, 'database'),
  ]) {
    if (existsSync(path.join(candidate, 'database.manifest.json')) || existsSync(path.join(candidate, 'migrations'))) {
      return candidate;
    }
  }
  return '';
}

function compareDatabaseSnapshots(currentSnapshot, baselineFiles) {
  const added = [];
  const changed = [];
  const removed = [];
  for (const [key, digest] of currentSnapshot) {
    if (!baselineFiles.has(key)) {
      added.push(key);
    } else if (baselineFiles.get(key) !== digest) {
      changed.push(key);
    }
  }
  for (const key of baselineFiles.keys()) {
    if (!currentSnapshot.has(key)) removed.push(key);
  }
  return {
    added: added.sort(),
    changed: changed.sort(),
    removed: removed.sort(),
  };
}

function validateDatabaseDiff(diff) {
  const issues = [];
  const warnings = [];
  const changedMigrations = diff.changed.filter((key) => !key.includes('/ddl/baseline/'));
  const changedBaselines = diff.changed.filter((key) => key.includes('/ddl/baseline/'));
  if (changedMigrations.length > 0) {
    issues.push(
      `retroactive database migration edits detected: ${changedMigrations.slice(0, 12).join(', ')}`,
    );
  }
  const addedMigrationModules = new Set(
    diff.added
      .filter((key) => key.includes('/migrations/'))
      .map((key) => key.split('/')[0]),
  );
  const allowedBaselines = changedBaselines.filter((key) =>
    addedMigrationModules.has(key.split('/')[0]),
  );
  const orphanBaselines = changedBaselines.filter(
    (key) => !addedMigrationModules.has(key.split('/')[0]),
  );
  if (orphanBaselines.length > 0) {
    issues.push(
      `retroactive database baseline edits without a new forward migration detected: ${orphanBaselines.slice(0, 12).join(', ')}`,
    );
  }
  for (const key of allowedBaselines) {
    warnings.push(`database baseline synchronized with a new forward migration: ${key}`);
  }
  if (diff.removed.length > 0) {
    issues.push(`database migration/baseline files disappeared: ${diff.removed.slice(0, 12).join(', ')}`);
  }
  return { issues, warnings };
}

function loadBaselineSnapshot(root, databaseModules) {
  const files = new Map();
  if (!existsSync(root)) return files;
  for (const module of databaseModules) {
    const baselineRoot = baselineModuleRoot(root, module.workspace);
    if (!baselineRoot) continue;
    const issues = [];
    addSqlSnapshot(files, module.workspace, baselineRoot, path.join(baselineRoot, 'ddl', 'baseline', 'postgres'), issues);
    addSqlSnapshot(files, module.workspace, baselineRoot, path.join(baselineRoot, 'migrations', 'postgres'), issues);
    for (const nestedDir of nestedModuleMigrationDirs(baselineRoot)) {
      addSqlSnapshot(files, module.workspace, baselineRoot, nestedDir, issues);
    }
  }
  return files;
}

function checkDatabaseUpdates({ settings, databaseModules }) {
  const validation = validateDatabaseAssets(databaseModules);
  const issues = [...validation.issues];
  const warnings = [...validation.warnings];
  const baseline = resolveBaselineRoot(settings, appRoot);
  if (baseline.explicit && !existsSync(baseline.root)) {
    issues.push(`database migration baseline directory does not exist: ${baseline.root}`);
  }
  const baselineFiles = baseline.source === 'unavailable'
    ? new Map()
    : loadBaselineSnapshot(baseline.root, databaseModules);
  const compared = baselineFiles.size > 0;
  const diff = compared
    ? compareDatabaseSnapshots(validation.snapshot, baselineFiles)
    : { added: [], changed: [], removed: [] };

  if (!compared && baseline.source === 'unavailable') {
    warnings.push(
      'database migration baseline unavailable; validated assets but could not diff against a previous build',
    );
  }
  const diffValidation = validateDatabaseDiff(diff);
  issues.push(...diffValidation.issues);
  warnings.push(...diffValidation.warnings);
  return {
    issues,
    warnings,
    summary: {
      ...validation.summary,
      ok: issues.length === 0,
      baselineRoot: baseline.root,
      baselineSource: baseline.source,
      compared,
      added: diff.added,
      changed: diff.changed,
      removed: diff.removed,
    },
  };
}

function runContractGates(env, verbose, selection) {
  const results = [];
  for (const [name, command, args] of CONTRACT_GATES) {
    const result = runProcess(command, args, { env, timeoutMs: 180_000 });
    results.push({ name, ...result });
    if (verbose && result.stdout.trim()) process.stdout.write(result.stdout);
  }
  if (selection.domain) {
    try {
      const oemContext = resolveOemReleaseContext({
        appRoot,
        oemDomain: selection.domain,
      });
      const bindingResult = runProcess(
        process.execPath,
        [
          path.join(appRoot, '..', 'sdkwork-specs', 'tools', 'check-oem-binding-standard.mjs'),
          '--root',
          '.',
          '--oem-domain',
          oemContext.domain,
          '--all',
          '--require-materialized',
          '--release-context',
        ],
        { env, timeoutMs: 180_000 },
      );
      results.push({ name: 'oem-binding-standard', ...bindingResult });
      if (verbose && bindingResult.stdout.trim()) process.stdout.write(bindingResult.stdout);
    } catch (error) {
      results.push({
        name: 'oem-binding-standard',
        status: 1,
        stdout: '',
        stderr: error instanceof Error ? error.message : String(error),
        durationMs: 0,
      });
    }
    // Container releases render their OEM runtime environment directly from
    // the immutable binding. They must not rewrite or verify the tracked
    // canonical topology carrier, which belongs to one developer profile at
    // a time and would otherwise dirty the repository on every OEM switch.
    const result = runProcess(
      process.execPath,
      [
        path.join(appRoot, 'scripts', 'check-oem-release.mjs'),
        '--oem-domain',
        selection.domain,
      ],
      { env, timeoutMs: 180_000 },
    );
    results.push({ name: 'oem-release-context', ...result });
    if (verbose && result.stdout.trim()) process.stdout.write(result.stdout);
  }
  return results;
}

function runNodeTests(env, verbose) {
  const result = runProcess('node', ['--test', ...NODE_TEST_FILES], {
    env,
    timeoutMs: 180_000,
  });
  return { name: 'node-unit-tests', ...result };
}

function printGateLine(entry, indent = '') {
  const label = entry.name;
  if (entry.status === 0) {
    console.log(`${indent}PASS ${label} (${(entry.durationMs / 1000).toFixed(1)}s)`);
  } else {
    console.log(`${indent}FAIL ${label} (${(entry.durationMs / 1000).toFixed(1)}s)`);
    const output = [entry.stderr, entry.stdout].filter(Boolean).join('\n');
    if (output.trim()) {
      console.log(`${indent}  ${tail(output).trim().split('\n').join(`\n${indent}  `)}`);
    }
  }
}

export function runReleasePreflight(settings = parseArgs([])) {
  const started = nowMs();
  const selection = resolveOemSelection(settings);
  const env = {
    ...process.env,
    ...(selection.domain ? { SDKWORK_OEM_DOMAIN: selection.domain } : {}),
    CARGO_TARGET_DIR: selection.cargoTarget.targetDir,
  };
  const summary = {
    ok: false,
    oemDomain: selection.domain,
    cargoTarget: selection.cargoTarget.targetDir,
    cargoTargetSource: selection.cargoTarget.source,
    metadata: null,
    codeInputs: null,
    database: null,
    contractGates: [],
    warnings: [],
    issues: [],
    durationMs: 0,
  };

  const metadataResult = runProcess('cargo', CONTAINER_DATABASE_ASSET_METADATA_ARGS, {
    env,
    timeoutMs: 180_000,
  });
  summary.metadata = {
    status: metadataResult.status,
    durationMs: metadataResult.durationMs,
  };
  if (metadataResult.status !== 0) {
    summary.issues.push(`cargo metadata --locked failed: ${tail(metadataResult.stderr || metadataResult.stdout)}`);
    summary.durationMs = nowMs() - started;
    return summary;
  }

  let metadata;
  try {
    metadata = JSON.parse(metadataResult.stdout);
  } catch (error) {
    summary.issues.push(`cargo metadata returned invalid JSON: ${error instanceof Error ? error.message : String(error)}`);
    summary.durationMs = nowMs() - started;
    return summary;
  }

  const databaseModules = resolveDatabaseAssetModulesFromMetadata(metadata);
  const codeInputs = checkCodeInputs({ appRootPath: appRoot, metadata, settings });
  summary.codeInputs = codeInputs;
  summary.issues.push(...codeInputs.issues);
  summary.warnings.push(...codeInputs.warnings);

  const database = checkDatabaseUpdates({ settings, databaseModules });
  summary.database = { ...database.summary, ok: database.issues.length === 0 };
  summary.issues.push(...database.issues);
  summary.warnings.push(...database.warnings);

  summary.contractGates = runContractGates(env, settings.verbose, selection);
  summary.contractGates.push(runNodeTests(env, settings.verbose));
  for (const gate of summary.contractGates) {
    if (gate.status !== 0) {
      summary.issues.push(
        `${gate.name} failed: ${tail(gate.stderr || gate.stdout).trim()}`,
      );
    }
  }

  summary.ok = summary.issues.length === 0;
  summary.durationMs = nowMs() - started;
  return summary;
}

function renderSummary(summary) {
  console.log(`[release-preflight] OEM domain: ${summary.oemDomain || '<none>'}`);
  console.log(`[release-preflight] Cargo target: ${summary.cargoTarget} (${summary.cargoTargetSource})`);
  console.log(`[release-preflight] metadata: ${summary.metadata?.status === 0 ? 'PASS' : 'FAIL'} (${((summary.metadata?.durationMs ?? 0) / 1000).toFixed(1)}s)`);
  if (summary.codeInputs) {
    const clean = summary.codeInputs.results.filter((entry) => entry.dirty.length === 0).length;
    console.log(`[release-preflight] code inputs: ${summary.codeInputs.issues.length === 0 ? 'PASS' : 'FAIL'} (${summary.codeInputs.results.length} repositories, ${clean} clean)`);
  }
  if (summary.database) {
    const db = summary.database;
    const diff = db.compared
      ? `, migration delta +${db.added.length} ~${db.changed.length} -${db.removed.length}`
      : ', baseline unavailable';
    console.log(`[release-preflight] database: ${db.ok ? 'PASS' : 'FAIL'} (${db.moduleCount} modules, ${db.migrationFiles} migrations, ${db.baselineFiles} baselines${diff})`);
  }
  for (const gate of summary.contractGates) printGateLine(gate, '  ');
  for (const warning of summary.warnings) console.log(`[release-preflight] WARN ${warning}`);
  for (const issue of summary.issues) console.log(`[release-preflight] ERROR ${issue}`);
  const label = summary.ok ? 'PASS' : 'FAIL';
  console.log(`[release-preflight] ${label} in ${(summary.durationMs / 1000).toFixed(1)}s`);
}

async function main(argv = process.argv.slice(2)) {
  const settings = parseArgs(argv);
  if (settings.help) {
    printHelp();
    return 0;
  }
  const summary = runReleasePreflight(settings);
  if (settings.json) {
    console.log(JSON.stringify(summary, null, 2));
  } else {
    renderSummary(summary);
  }
  return summary.ok ? 0 : 1;
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  main().then((code) => {
    process.exitCode = code;
  }).catch((error) => {
    console.error(`[release-preflight] ${error instanceof Error ? error.message : String(error)}`);
    process.exitCode = 1;
  });
}

export {
  buildInputRepositories,
  compareDatabaseSnapshots,
  loadBaselineSnapshot,
  parseArgs,
  normalizeDatabaseSnapshotSource,
  validateDatabaseDiff,
  validateDatabaseAssets,
};
