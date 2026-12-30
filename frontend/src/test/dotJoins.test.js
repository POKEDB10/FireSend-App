import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

it('The speed bar, Stats and the image viewer join values without bullet dots', () => {
  for (const f of ['components/QuickHUDOverlay.jsx', 'pages/StatsPage.jsx', 'viewers/ImageViewer.jsx']) {
    expect(read(f), f).not.toContain('•');
  }
  const speed = read('components/QuickHUDOverlay.jsx');
  expect(speed).toContain('{active} active,');
  expect(speed).toContain('{stats.waiting} waiting');
  const stats = read('pages/StatsPage.jsx');
  expect(stats).toContain('label="Files finished"');
  expect(stats).toContain('label="Open for"');
  expect(stats).toContain('${active} active, ${queued} queued');
});

it('the settings page list has no decorative dot and the local upload target is labelled', () => {
  const settings = read('pages/settings/AdvancedSettings.jsx');
  expect(settings).toContain('<nav className="fs-settings-nav" aria-label="Settings pages">');
  expect(settings.split('<nav className="fs-settings-nav"')[1].split('</nav>')[0]).not.toMatch(/dot|•|·/);
  expect(settings).not.toContain('fs-settings-nav-tree-item__dot');
  expect(read('index.css')).not.toContain('.fs-settings-nav-tree-item__dot');
  const local = read('components/LocalBrowser.jsx');
  expect(local).not.toContain("{'-> '}");
  expect(local).toContain("`to ${remoteTargetPath || '/'}`");
});
