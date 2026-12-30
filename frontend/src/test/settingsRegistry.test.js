import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import process from 'node:process';
import { dirname, join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { expect, it } from 'vitest';
import { desktopRows, transferRows, settingRow } from '../pages/settings/registry.ts';
import { SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const rows = [...Object.entries(desktopRows), ...Object.entries(transferRows)];

it('holds all 219 keys with the audited statuses', () => {
  expect(rows).toHaveLength(219);
  const count = (s) => rows.filter(([, r]) => r.status === s).length;
  expect([count('wired'), count('partial'), count('upcoming'), count('retired')]).toEqual([45, 5, 167, 2]);
  expect(rows.filter(([, r]) => r.pendingSchema)).toHaveLength(29);
});

it('has a row for every key the settings pages write', () => {
  const simple = readFileSync(join(SRC, 'pages/settings/SimpleSettings.jsx'), 'utf8');
  const keys = [...SETTINGS_FIELDS.map((f) => f.key), ...[...simple.matchAll(/onUpdate(?:Transfer)?Setting\(\s*'(\w+)'/g)].map((m) => m[1])];
  expect(keys.length).toBeGreaterThan(55);
  expect(keys.filter((k) => !settingRow(k))).toEqual([]);
});

it('records the Stage 3a decisions', () => {
  expect(settingRow('sshAgentForwarding').status).toBe('retired');
  expect(settingRow('sshAgentAuthEnabled')).toMatchObject({ status: 'upcoming', pendingSchema: true });
  expect(settingRow('soundAlertOnComplete').status).toBe('upcoming');
  expect(settingRow('closeToTrayWhenIdle').status).toBe('wired');
  expect(settingRow('downloadBandwidthLimitKbps').status).toBe('wired');
  expect(settingRow('skipZeroByteFiles').status).toBe('partial');
  expect(settingRow('statusTimeoutSecs').status).toBe('wired');
  expect(settingRow('no-such-key')).toBeUndefined();
});

it('uses type-only imports and loads under plain node', () => {
  const file = join(SRC, 'pages/settings/registry.ts');
  const imports = readFileSync(file, 'utf8').split('\n').filter((l) => /^import\b/.test(l));
  expect(imports.every((l) => l.startsWith('import type '))).toBe(true);
  const out = execFileSync(process.execPath, ['--input-type=module', '-e',
    `const m = await import(${JSON.stringify(pathToFileURL(file).href)}); console.log(Object.keys(m.desktopRows).length + Object.keys(m.transferRows).length);`],
  { encoding: 'utf8' });
  expect(out.trim()).toBe('219');
});
