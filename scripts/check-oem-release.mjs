#!/usr/bin/env node

import { spawnSync } from 'node:child_process';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

import { resolveOemReleaseContext } from './oem-release-context.mjs';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const specsRoot = path.resolve(appRoot, '..', 'sdkwork-specs');

function run(args) {
  const result = spawnSync(process.execPath, args, {
    cwd: appRoot,
    stdio: 'inherit',
    windowsHide: true,
  });
  if (result.error) throw result.error;
  if (result.status !== 0) process.exit(result.status ?? 1);
}

const argv = process.argv.slice(2);
let explicitDomain = String(process.env.SDKWORK_OEM_DOMAIN ?? '').trim();
for (let index = 0; index < argv.length; index += 1) {
  if (argv[index] === '--oem-domain') {
    const value = String(argv[++index] ?? '').trim();
    if (!value || value.startsWith('-')) {
      throw new Error('--oem-domain requires a value');
    }
    explicitDomain = value;
  } else {
    throw new Error(`unsupported option: ${argv[index]}`);
  }
}

const bindingArgs = [
  path.join(specsRoot, 'tools', 'check-oem-binding-standard.mjs'),
  '--root',
  '.',
  '--all',
  '--require-materialized',
];
if (explicitDomain) {
  const context = resolveOemReleaseContext({ appRoot, oemDomain: explicitDomain });
  bindingArgs.push('--oem-domain', context.domain, '--release-context');
} else {
  // Repository-wide release checks are intentionally independent of whichever
  // OEM is currently materialized in the developer profile carriers.
  bindingArgs.push('--release-context');
}
run(bindingArgs);
run([
  path.join(specsRoot, 'tools', 'check-brand-domains.mjs'),
  '--root',
  '.',
]);
