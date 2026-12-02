// Smoke test: the container build stages the catalog bundle into the image
// context (module catalog dir, re-stamped migration, loader binary).
import assert from 'node:assert/strict'
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import path from 'node:path'
import test from 'node:test'
import { stageSkillsCatalog } from '../scripts/build-api-cloud-gateway-container.mjs'

test('stageSkillsCatalog stages the bundle into the skills module', async () => {
  const bundleRoot = await mkdtemp(path.join(tmpdir(), 'skills-catalog-bundle-'))
  const imageDir = await mkdtemp(path.join(tmpdir(), 'gateway-image-'))
  const releaseDir = await mkdtemp(path.join(tmpdir(), 'gateway-release-'))
  try {
    await mkdir(path.join(bundleRoot, 'files'), { recursive: true })
    for (const file of ['skills.ndjson.gz', 'categories.json', 'counts.json', 'index.json', '0001_skills_baseline.sql']) {
      await writeFile(path.join(bundleRoot, 'files', file), `fixture ${file}\n`)
    }
    // The migration is staged verbatim; give it a stable fixture body.
    const migrationBody = '-- sdkwork:migration\n-- id: 0006_skills_market_snapshot\n'
    await writeFile(path.join(bundleRoot, 'files', '0006_skills_market_snapshot.up.sql'), migrationBody)
    await writeFile(
      path.join(bundleRoot, 'catalog.manifest.json'),
      `${JSON.stringify({ kind: 'sdkwork.skills-catalog-bundle', rows: 3, contractVersion: '2.2.0', sha256: 'abc123' })}\n`,
    )
    const loader = path.join(releaseDir, 'sdkwork-skills-catalog-sync')
    await writeFile(loader, '#!/bin/sh\n')

    process.env.SDKWORK_SKILLS_CATALOG_DIST = bundleRoot
    process.env.SDKMORK_SKILLS_CATALOG_LOADER = loader
    await mkdir(path.join(imageDir, 'database-modules', 'sdkwork-skills', 'database', 'migrations', 'postgres'), { recursive: true })

    await stageSkillsCatalog({ imageBuildDir: imageDir, releaseDir })

    const moduleRoot = path.join(imageDir, 'database-modules', 'sdkwork-skills', 'database')
    await stat(path.join(moduleRoot, 'catalog', 'skills.ndjson.gz'))
    await stat(path.join(moduleRoot, 'catalog', 'catalog.manifest.json'))
    // The catalog migration is re-registered after the module's own 0006.
    assert.equal(
      await readFile(path.join(moduleRoot, 'migrations', 'postgres', '0100_skills_market_snapshot_restamp.up.sql'), 'utf8'),
      migrationBody,
    )
    // The boot probe compares this digest with the one the database committed.
    assert.equal(
      (await readFile(path.join(moduleRoot, 'catalog', 'catalog.digest'), 'utf8')).trim(),
      'abc123',
    )
    await stat(path.join(imageDir, 'bin', 'sdkwork-skills-catalog-sync'))
    const descriptor = JSON.parse(await readFile(path.join(imageDir, 'container', 'skills-catalog.json'), 'utf8'))
    assert.equal(descriptor.module, 'sdkwork-skills')
  } finally {
    delete process.env.SDKWORK_SKILLS_CATALOG_DIST
    delete process.env.SDKMORK_SKILLS_CATALOG_LOADER
    await rm(bundleRoot, { recursive: true, force: true })
    await rm(imageDir, { recursive: true, force: true })
    await rm(releaseDir, { recursive: true, force: true })
  }
})

test('stageSkillsCatalog leaves an image without a bundle untouched', async () => {
  const emptyRoot = await mkdtemp(path.join(tmpdir(), 'skills-catalog-empty-'))
  const imageDir = await mkdtemp(path.join(tmpdir(), 'gateway-image-'))
  try {
    process.env.SDKWORK_SKILLS_CATALOG_DIST = emptyRoot
    await stageSkillsCatalog({ imageBuildDir: imageDir, releaseDir: emptyRoot })
    // No bundle: the image keeps its schema and seeds and gains no catalog.
    await assert.rejects(stat(path.join(imageDir, 'database-modules', 'sdkwork-skills', 'database', 'catalog')))
  } finally {
    delete process.env.SDKWORK_SKILLS_CATALOG_DIST
    await rm(emptyRoot, { recursive: true, force: true })
    await rm(imageDir, { recursive: true, force: true })
  }
})
