import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

it('the Stats page uses short plain titles and no filler sub lines', () => {
  const src = read('pages/StatsPage.jsx');
  expect(src).toContain('<h1>Stats</h1>');
  expect(src).toContain('<h2>Speed, last 60 seconds</h2>');
  for (const title of ['Recent transfers', 'Servers', 'Details']) {
    expect(src).toContain(`'${title}'`);
  }
  for (const filler of [
    'Transfer Analytics & Performance Dashboard',
    'Continuous network bandwidth telemetry',
    'Real-Time Bandwidth Throughput',
    'Continuous rolling 60-second telemetry',
    'Server Profile Transfer History',
    'Aggregated transfer volume and file counts',
  ]) expect(src, filler).not.toContain(filler);
});

it('modal titles say what the dialog is for, and the palette has no brand footer', () => {
  expect(read('components/SyncReviewModal.jsx')).toMatch(/>\s*Review sync\s*<\/h3>/);
  expect(read('components/PermissionsModal.jsx')).toContain('<h3 className="fs-modal-title">Permissions and owner</h3>');
  expect(read('components/IntegrityRecheckModal.jsx')).toContain('<h3>Compare with the server</h3>');
  expect(read('components/settings/ThemeStudioPanel.jsx')).toContain('<SettingsGroup title="Theme">');
  expect(read('components/CommandPaletteModal.jsx')).not.toContain('FireSend Command Palette');
});
