import assert from 'node:assert/strict';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';

import {
  compareDatabaseSnapshots,
  loadBaselineSnapshot,
  normalizeDatabaseSnapshotSource,
  parseArgs,
  validateDatabaseDiff,
  validateDatabaseAssets,
} from './release-preflight.mjs';

async function writeFixtureModule(root, workspace, {
  baseline = '-- baseline\n',
  migrations = [['0001_init.up.sql', '-- up\n'], ['0001_init.down.sql', '-- down\n']],
  manifest = {},
} = {}) {
  const databaseRoot = path.join(root, workspace, 'database');
  await mkdir(path.join(databaseRoot, 'ddl', 'baseline', 'postgres'), { recursive: true });
  await mkdir(path.join(databaseRoot, 'migrations', 'postgres'), { recursive: true });
  await writeFile(path.join(databaseRoot, 'ddl', 'baseline', 'postgres', '0001_baseline.sql'), baseline);
  for (const [name, content] of migrations) {
    await writeFile(path.join(databaseRoot, 'migrations', 'postgres', name), content);
  }
  await writeFile(
    path.join(databaseRoot, 'database.manifest.json'),
    `${JSON.stringify({
      schemaVersion: 2,
      kind: 'sdkwork.database.module',
      databaseRole: 'authoritative-server',
      moduleId: workspace.replace(/^sdkwork-/u, ''),
      engines: ['postgres'],
      baselineStrategy: 'baseline-plus-migrations',
      paths: { migrations: 'migrations' },
      ...manifest,
    })}\n`,
  );
  return {
    databaseRoot,
    hostCrate: `${workspace}-database-host`,
    moduleId: workspace.replace(/^sdkwork-/u, ''),
    workspace,
    extraPaths: [],
  };
}

test('release preflight parses OEM and baseline options deterministically', () => {
  const settings = parseArgs([
    '--oem-domain',
    'BirdCoder.com',
    '--db-baseline',
    'previous/database-modules',
    '--allow-dirty',
  ]);
  assert.equal(settings.oemDomain, 'birdcoder.com');
  assert.equal(settings.dbBaseline, 'previous/database-modules');
  assert.equal(settings.allowDirty, true);
  assert.throws(() => parseArgs(['--unknown']), /unsupported option/u);
});

test('database asset validation accepts canonical baseline and migration assets', async () => {
  const root = await mkdtemp(path.join(tmpdir(), 'release-preflight-db-'));
  try {
    const module = await writeFixtureModule(root, 'sdkwork-alpha');
    const result = validateDatabaseAssets([module]);
    assert.deepEqual(result.issues, []);
    assert.equal(result.summary.moduleCount, 1);
    assert.equal(result.summary.baselineFiles, 1);
    assert.equal(result.summary.migrationFiles, 2);
    assert.equal(result.snapshot.size, 3);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('database preflight snapshots nested database-module migrations', async () => {
  const root = await mkdtemp(path.join(tmpdir(), 'release-preflight-nested-db-'));
  try {
    const module = await writeFixtureModule(root, 'sdkwork-alpha');
    const nested = path.join(
      module.databaseRoot,
      'modules',
      'payment-control-plane',
      'migrations',
      'postgres',
    );
    await mkdir(nested, { recursive: true });
    await writeFile(path.join(nested, '0001_owner_inclusive_keys.up.sql'), '-- nested up\n');

    const current = validateDatabaseAssets([module]);
    assert.deepEqual(current.issues, []);
    assert.equal(current.summary.migrationFiles, 3);
    const nestedKey = 'sdkwork-alpha/modules/payment-control-plane/migrations/postgres/0001_owner_inclusive_keys.up.sql';
    assert.equal(current.snapshot.has(nestedKey), true);

    const previous = path.join(root, 'previous');
    const previousModule = await writeFixtureModule(previous, 'sdkwork-alpha', {
      baseline: '-- old baseline\n',
    });
    const baseline = loadBaselineSnapshot(previous, [module]);
    const diff = compareDatabaseSnapshots(current.snapshot, baseline);
    assert.equal(diff.added.includes(nestedKey), true);
    assert.deepEqual(
      validateDatabaseDiff(diff).issues,
      [],
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('database asset validation rejects retroactive-hazard and malformed assets', async () => {
  const root = await mkdtemp(path.join(tmpdir(), 'release-preflight-db-bad-'));
  try {
    const alpha = await writeFixtureModule(root, 'sdkwork-alpha', {
      baseline: '-- baseline\r\n',
      migrations: [
        ['0001_init.up.sql', '-- up\r\n'],
        ['bad-name.sql', '-- invalid\n'],
        ['0002_orphan.down.sql', '-- down only\n'],
      ],
    });
    const beta = await writeFixtureModule(root, 'sdkwork-beta', {
      manifest: { moduleId: 'alpha', engines: ['sqlite'], baselineStrategy: 'legacy' },
    });
    const result = validateDatabaseAssets([alpha, beta]);
    const joined = result.issues.join('\n');
    assert.match(joined, /CRLF detected/u);
    assert.match(joined, /invalid migration file name 'bad-name\.sql'/u);
    assert.match(joined, /down migration '0002_orphan' has no matching \.up\.sql/u);
    assert.match(joined, /duplicate moduleId 'alpha'/u);
    assert.match(joined, /engines must include postgres/u);
    assert.match(joined, /invalid baselineStrategy 'legacy'/u);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test('database snapshot comparison reports added, changed, and removed migrations', () => {
  const current = new Map([
    ['sdkwork-alpha/migrations/postgres/0001_init.up.sql', 'same'],
    ['sdkwork-alpha/migrations/postgres/0002_add.up.sql', 'new'],
    ['sdkwork-alpha/migrations/postgres/0003_edit.up.sql', 'edited'],
  ]);
  const baseline = new Map([
    ['sdkwork-alpha/migrations/postgres/0001_init.up.sql', 'same'],
    ['sdkwork-alpha/migrations/postgres/0003_edit.up.sql', 'original'],
    ['sdkwork-alpha/migrations/postgres/0004_removed.up.sql', 'removed'],
  ]);
  assert.deepEqual(compareDatabaseSnapshots(current, baseline), {
    added: ['sdkwork-alpha/migrations/postgres/0002_add.up.sql'],
    changed: ['sdkwork-alpha/migrations/postgres/0003_edit.up.sql'],
    removed: ['sdkwork-alpha/migrations/postgres/0004_removed.up.sql'],
  });
});

test('database diff allows a baseline fold only with a new forward migration', () => {
  const allowed = validateDatabaseDiff({
    added: ['sdkwork-alpha/migrations/postgres/0023_catalog_visibility.up.sql'],
    changed: ['sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql'],
    removed: [],
  });
  assert.deepEqual(allowed.issues, []);
  assert.match(allowed.warnings.join('\n'), /baseline synchronized with a new forward migration/u);

  const orphan = validateDatabaseDiff({
    added: [],
    changed: ['sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql'],
    removed: [],
  });
  assert.match(orphan.issues.join('\n'), /baseline edits without a new forward migration/u);

  const editedMigration = validateDatabaseDiff({
    added: ['sdkwork-alpha/migrations/postgres/0023_catalog_visibility.up.sql'],
    changed: ['sdkwork-alpha/migrations/postgres/0022_existing.up.sql'],
    removed: [],
  });
  assert.match(editedMigration.issues.join('\n'), /retroactive database migration edits/u);
});

test('database snapshot normalization accepts standards-mandated folded marker relabels', async () => {
  assert.equal(
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql',
      'CREATE TABLE alpha(id BIGINT);\n-- folded migration: migrations/postgres/0001_init.up.sql\n',
    ),
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql',
      'CREATE TABLE alpha(id BIGINT);\n-- baseline legacy block: migrations/postgres/0001_init.up.sql\n',
    ),
  );
  assert.equal(
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql',
      '-- folded migration: database/migrations/postgres/0004_download.up.sql\nCREATE TABLE alpha(id BIGINT);\n',
    ),
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql',
      '-- baseline legacy block: migrations/postgres/0004_download.up.sql\nCREATE TABLE alpha(id BIGINT);\n',
    ),
  );
  assert.notEqual(
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql',
      'CREATE TABLE alpha(id BIGINT);\n',
    ),
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql',
      'CREATE TABLE alpha(id BIGINT, name TEXT);\n',
    ),
  );
  assert.notEqual(
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/migrations/postgres/0001_init.up.sql',
      '-- folded migration: marker\n',
    ),
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/migrations/postgres/0001_init.up.sql',
      '-- baseline legacy block: marker\n',
    ),
  );
});

test('database snapshot normalization restores escaped folded migration separators without hiding DDL', () => {
  const key = 'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql';
  assert.equal(
    normalizeDatabaseSnapshotSource(
      key,
      'CREATE TABLE alpha(id BIGINT);\\n\\n-- folded migration: migrations/postgres/0005_x.up.sql\\nCREATE TABLE beta(id BIGINT);\\n',
    ),
    normalizeDatabaseSnapshotSource(
      key,
      'CREATE TABLE alpha(id BIGINT);\n\n-- baseline legacy block: migrations/postgres/0005_x.up.sql\nCREATE TABLE beta(id BIGINT);\n',
    ),
  );
  assert.notEqual(
    normalizeDatabaseSnapshotSource(
      key,
      'CREATE TABLE alpha(id BIGINT);\\n\\n-- folded migration: migrations/postgres/0005_x.up.sql\\nCREATE TABLE beta(id BIGINT);\\n',
    ),
    normalizeDatabaseSnapshotSource(
      key,
      'CREATE TABLE alpha(id BIGINT);\n\n-- folded migration: migrations/postgres/0005_x.up.sql\nCREATE TABLE beta(id BIGINT, name TEXT);\n',
    ),
  );
});

test('database snapshot normalization accepts only table-owned CHECK guard hardening', () => {
  const key = 'sdkwork-alpha/ddl/baseline/postgres/0001_alpha_baseline.sql';
  assert.equal(
    normalizeDatabaseSnapshotSource(
      key,
      "IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_alpha_owner') THEN\n",
    ),
    normalizeDatabaseSnapshotSource(
      key,
      "IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_alpha_owner' AND conrelid = 'alpha'::regclass) THEN\n",
    ),
  );
  assert.notEqual(
    normalizeDatabaseSnapshotSource(
      key,
      "IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_alpha_owner') THEN\n",
    ),
    normalizeDatabaseSnapshotSource(
      key,
      "IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conname = 'chk_alpha_owner' AND conrelid = 'beta'::regclass) THEN\n",
    ),
  );
  assert.notEqual(
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/migrations/postgres/0002_guard.up.sql',
      "WHERE conname = 'chk_alpha_owner' AND conrelid = 'alpha'::regclass\n",
    ),
    normalizeDatabaseSnapshotSource(
      'sdkwork-alpha/migrations/postgres/0002_guard.up.sql',
      "WHERE conname = 'chk_alpha_owner'\n",
    ),
  );
});
