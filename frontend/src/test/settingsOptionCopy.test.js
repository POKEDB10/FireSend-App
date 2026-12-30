import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';
import { PERFORMANCE_PRESETS, SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const optionsOf = (key) => Object.fromEntries(SETTINGS_FIELDS.find((f) => f.key === key).options);

it('preset descriptions state the numbers without filler, and the numbers match the preset', () => {
  const byId = Object.fromEntries(PERFORMANCE_PRESETS.map((p) => [p.id, p]));
  expect(byId.balanced.description).toBe('12 files at the same time over 8 connections.');
  expect(byId.throughput.description).toBe('32 files at the same time over 16 connections. For many small files.');
  expect(byId.low.description).toBe('4 files at the same time over 2 connections, no animations. For slow PCs and small servers.');
  expect(byId.balanced.transfers).toMatchObject({ maxParallelFiles: 12, sessionPoolSize: 8 });
  expect(byId.throughput.transfers).toMatchObject({ maxParallelFiles: 32, sessionPoolSize: 16, sftpRequestKib: 248 });
  expect(byId.low.transfers).toMatchObject({ maxParallelFiles: 4, sessionPoolSize: 2 });
  expect(byId.low.desktop).toMatchObject({ forceReducedMotion: true });
});

it('option labels name the choice without a dash-joined sales line', () => {
  const schema = readFileSync(join(SRC, 'pages/settings/settingsSchema.js'), 'utf8');
  const simple = readFileSync(join(SRC, 'pages/settings/settingsActions.jsx'), 'utf8');
  for (const text of [schema, simple]) {
    expect(text).not.toMatch(/'[^'\n]* — [^'\n]*'\]/);
    expect(text).not.toMatch(/>[^<\n]* — [^<\n]*<\/option>/);
  }
  expect(simple).toContain('<option value="rename">Keep both (rename the new file)</option>');
  expect(simple).not.toContain('archiveDefaultFormat');
  const units = SETTINGS_FIELDS.find((f) => f.key === 'filesizeDisplayFormat');
  expect(units).toMatchObject({ label: 'Data units', defaultValue: 'auto' });
  expect(units.options).toEqual([
    ['auto', 'Same as the system language'],
    ['decimal_si', 'International (KB, MB, GB)'],
    ['french', 'French (Ko, Mo, Go)'],
    ['cyrillic', 'Cyrillic (КБ, МБ, ГБ)'],
    ['binary_iec', 'Technical (KiB, MiB, GiB)'],
    ['bytes', 'All bytes (1,048,576)'],
  ]);
});

it('conflict choices are exactly what the engine does, and presets write only keys it reads', () => {
  for (const key of ['uploadConflictPolicy', 'downloadConflictPolicy']) {
    expect(Object.keys(optionsOf(key))).toEqual(['overwrite', 'rename', 'skip']);
  }
  for (const preset of PERFORMANCE_PRESETS) expect(preset.transfers).not.toHaveProperty('resumeOnRestart');
});

it('number ranges are the ones the engine keeps, so no value is silently changed on save', () => {
  const range = (key) => { const f = SETTINGS_FIELDS.find((r) => r.key === key); return [f.min, f.max]; };
  expect(range('connectTimeoutSecs')).toEqual([3, 120]);
  expect(range('keepaliveIntervalSecs')).toEqual([2, 120]);
  expect(range('sftpRequestKib')).toEqual([32, 248]);
  expect(range('largeFileParallelThresholdMb')).toEqual([8, 2048]);
  expect(range('largeFileStreams')).toEqual([1, 8]);
  for (const f of SETTINGS_FIELDS) expect(String(f.unit || '')).not.toMatch(/0 to disable/);
  for (const preset of PERFORMANCE_PRESETS) {
    if (preset.transfers.sftpRequestKib != null) expect(preset.transfers.sftpRequestKib).toBeLessThanOrEqual(248);
  }
  expect(SETTINGS_FIELDS.find((f) => f.key === 'archiveCompressionLevel').help).toMatch(/^ZIP archives only\./);
});

it('says that big uploads and downloads are split, too', () => {
  const help = (key) => SETTINGS_FIELDS.find((f) => f.key === key).help;
  expect(help('largeFileParallelThresholdMb')).toMatch(/Uploads and downloads are split from 64 MiB on: into 6 parts/);
  expect(SETTINGS_FIELDS.find((f) => f.key === 'largeFileStreams').label).toBe('Parts per split file');
});
