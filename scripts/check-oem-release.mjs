#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

import { resolveOemReleaseContext } from './oem-release-context.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const specsRoot = path.resolve(appRoot, '..', 'sdkwork-specs');

function envValue(filePath, key) {
  if (!existsSync(filePath)) return '';
  const line = readFileSync(filePath, 'utf8')
    .replace(/\r\n/gu, '\n')
    .split('\n')
    .find((entry) => entry.startsWith(`${key}=`));
  return line ? line.slice(key.length + 1).trim() : '';
}

function run(args) {
  const result = spawnSync(process.execPath, args, {
    cwd: appRoot,
    stdio: 'inherit',
    windowsHide: true,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}

const canonicalProfile = path.join(appRoot, 'etc', 'topology', 'standalone.production.env');
const domain = String(process.env.SDKWORK_OEM_DOMAIN ?? '').trim()
  || envValue(canonicalProfile, 'SDKWORK_OEM_DOMAIN');
if (!domain) {
  throw new Error(
    'no OEM domain selected: set SDKWORK_OEM_DOMAIN or materialize a canonical OEM profile first',
  );
}
const context = resolveOemReleaseContext({ appRoot, oemDomain: domain });
const canonicalKey = envValue(canonicalProfile, 'SDKWORK_OEM');
if (canonicalKey && canonicalKey !== context.key) {
  throw new Error(
    `canonical profile records SDKWORK_OEM=${canonicalKey}, selected ${context.key} (${context.domain})`,
  );
}

run([
  path.join(specsRoot, 'tools', 'check-oem-binding-standard.mjs'),
  '--root',
  '.',
  '--oem',
  context.key,
  '--all',
  '--require-materialized',
]);
run([
  path.join(specsRoot, 'tools', 'check-brand-domains.mjs'),
  '--root',
  '.',
]);
run([
  path.join(specsRoot, 'tools', 'oem-build-context.mjs'),
  '--root',
  '.',
  '--oem-domain',
  context.domain,
  '--check',
]);
