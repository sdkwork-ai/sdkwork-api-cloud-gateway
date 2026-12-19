// The --without-seeds-data container variant: seed payloads and the skills
// catalog are stripped from the staged context and boot-time seeding is
// disabled in the staged manifests, so an upgrade-only image never touches
// seed files that are not shipped. The default build must stay untouched.
import assert from 'node:assert/strict'
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import test from 'node:test'
import {
  parseArgs,
  stageSkillsCatalog,
  stripSeedsDataFromBuildContext,
  validateImageManifestRecord,
} from './build-api-cloud-gateway-container.mjs'

test('parseArgs defaults to the with-seeds variant', () => {
  assert.equal(parseArgs([]).withoutSeedsData, false)
  assert.equal(parseArgs([]).noCache, false)
  assert.equal(parseArgs(['--without-seeds-data']).withoutSeedsData, true)
  assert.equal(parseArgs(['--no-cache']).noCache, true)
})

test('stripSeedsDataFromBuildContext removes seed payloads and disables boot seeding', async () => {
  const imageDir = await mkdtemp(path.join(tmpdir(), 'gateway-nos-'))
  try {
    // Module with the standard seeds path and seedOnBoot enabled.
    const alphaDb = path.join(imageDir, 'database-modules', 'sdkwork-alpha', 'database')
    await mkdir(path.join(alphaDb, 'seeds', 'common'), { recursive: true })
    await writeFile(path.join(alphaDb, 'seeds', 'common', '001_big.sql'), '-- fixture seed\n')
    await mkdir(path.join(alphaDb, 'migrations', 'postgres'), { recursive: true })
    await writeFile(path.join(alphaDb, 'migrations', 'postgres', '0001_init.up.sql'), '-- fixture migration\n')
    await writeFile(
      path.join(alphaDb, 'database.manifest.json'),
      `${JSON.stringify({
        moduleId: 'alpha',
        lifecycle: { seedOnBoot: true, autoMigrate: false },
        paths: { seeds: 'seeds', migrations: 'migrations' },
      })}\n`,
    )

    // Module with a declared non-default seeds path, seeding already off.
    const betaDb = path.join(imageDir, 'database-modules', 'sdkwork-beta', 'database')
    await mkdir(path.join(betaDb, 'data', 'seeds'), { recursive: true })
    await writeFile(path.join(betaDb, 'data', 'seeds', '002_seed.sql'), '-- fixture seed\n')
    await writeFile(
      path.join(betaDb, 'database.manifest.json'),
      `${JSON.stringify({
        moduleId: 'beta',
        lifecycle: { seedOnBoot: false },
        paths: { seeds: 'data/seeds' },
      })}\n`,
    )

    // Module without a seeds directory or lifecycle block.
    const gammaDb = path.join(imageDir, 'database-modules', 'sdkwork-gamma', 'database')
    await mkdir(path.join(gammaDb, 'migrations', 'postgres'), { recursive: true })
    await writeFile(
      path.join(gammaDb, 'database.manifest.json'),
      `${JSON.stringify({ moduleId: 'gamma' })}\n`,
    )

    const result = await stripSeedsDataFromBuildContext(imageDir, [
      'sdkwork-alpha',
      'sdkwork-beta',
      'sdkwork-gamma',
    ])

    assert.deepEqual(result, { modulesStripped: 3, manifestsUpdated: 1 })
    await assert.rejects(stat(path.join(alphaDb, 'seeds')))
    await assert.rejects(stat(path.join(betaDb, 'data', 'seeds')))
    // Migrations stay packaged; only seed data is stripped.
    await stat(path.join(alphaDb, 'migrations', 'postgres', '0001_init.up.sql'))
    const alphaManifest = JSON.parse(await readFile(path.join(alphaDb, 'database.manifest.json'), 'utf8'))
    assert.equal(alphaManifest.lifecycle.seedOnBoot, false)
    assert.equal(alphaManifest.moduleId, 'alpha')
    assert.equal(alphaManifest.paths.seeds, 'seeds')
  } finally {
    await rm(imageDir, { recursive: true, force: true })
  }
})

test('stageSkillsCatalog skips the catalog for the without-seeds-data variant', async () => {
  const bundleRoot = await mkdtemp(path.join(tmpdir(), 'skills-catalog-bundle-'))
  const imageDir = await mkdtemp(path.join(tmpdir(), 'gateway-nos-'))
  const releaseDir = await mkdtemp(path.join(tmpdir(), 'gateway-release-'))
  try {
    await mkdir(path.join(bundleRoot, 'files'), { recursive: true })
    await writeFile(path.join(bundleRoot, 'files', 'skills.ndjson.gz'), 'fixture\n')
    await writeFile(
      path.join(bundleRoot, 'catalog.manifest.json'),
      `${JSON.stringify({ kind: 'sdkwork.skills-catalog-bundle', rows: 1, contractVersion: '2.2.0', sha256: 'abc123' })}\n`,
    )
    const loader = path.join(releaseDir, 'sdkwork-skills-catalog-sync')
    await writeFile(loader, '#!/bin/sh\n')
    await mkdir(path.join(imageDir, 'database-modules', 'sdkwork-skills', 'database', 'migrations', 'postgres'), { recursive: true })

    process.env.SDKWORK_SKILLS_CATALOG_DIST = bundleRoot
    process.env.SDKMORK_SKILLS_CATALOG_LOADER = loader
    await stageSkillsCatalog({ imageBuildDir: imageDir, releaseDir, includeSeedsData: false })

    const moduleRoot = path.join(imageDir, 'database-modules', 'sdkwork-skills', 'database')
    await assert.rejects(stat(path.join(moduleRoot, 'catalog')))
    await assert.rejects(stat(path.join(imageDir, 'bin', 'sdkwork-skills-catalog-sync')))
  } finally {
    delete process.env.SDKWORK_SKILLS_CATALOG_DIST
    delete process.env.SDKMORK_SKILLS_CATALOG_LOADER
    await rm(bundleRoot, { recursive: true, force: true })
    await rm(imageDir, { recursive: true, force: true })
    await rm(releaseDir, { recursive: true, force: true })
  }
})

test('image manifest validation accepts the seeds variant marker', () => {
  const valid = {
    schemaVersion: '2026-08-08.container-image.v1',
    packageId: 'container-x64-standalone-container-oci',
    version: '0.1.0',
    repoDigest: null,
    imageId: `sha256:${'a'.repeat(64)}`,
    sizeBytes: 1024,
  }
  assert.deepEqual(validateImageManifestRecord(valid, { version: '0.1.0' }), [])
  assert.deepEqual(
    validateImageManifestRecord({ ...valid, seedsDataIncluded: false }, { version: '0.1.0' }),
    [],
  )
  assert.ok(
    validateImageManifestRecord(
      { ...valid, seedsDataIncluded: 'no' },
      { version: '0.1.0' },
    ).some((issue) => issue.includes('seedsDataIncluded')),
  )
})
