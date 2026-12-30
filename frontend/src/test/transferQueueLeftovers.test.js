import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const FRONTEND = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const readJson = (name) => JSON.parse(readFileSync(join(FRONTEND, name), 'utf8'));

// p-queue and p-retry were only used by the JS transfer queue that spec 109 removed (the Rust engine queues and retries).
it('the packages of the removed JS transfer queue are gone from package.json and the lockfile', () => {
  const pkg = readJson('package.json');
  const lock = readJson('package-lock.json');
  for (const name of ['p-queue', 'p-retry']) {
    expect(pkg.dependencies?.[name], name).toBeUndefined();
    expect(pkg.devDependencies?.[name], name).toBeUndefined();
    expect(lock.packages[''].dependencies?.[name], name).toBeUndefined();
    expect(lock.packages[`node_modules/${name}`], name).toBeUndefined();
  }
});
