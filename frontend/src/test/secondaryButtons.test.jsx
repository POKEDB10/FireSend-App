// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';
import { desktopClient } from '../client/desktopClient.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
const count = (text, re) => (text.match(re) || []).length;
afterEach(cleanup);

it('secondary actions use the one secondary look (chrome)', () => {
  const url = read('components/RemoteUrlUploadModal.jsx');
  expect(url).not.toMatch(/variant="btn"/);
  expect(count(url, /variant="chrome"(?! active)/g)).toBe(4);
  expect(read('pages/settings/SimpleSettings.jsx')).not.toMatch(/variant="settings" tone="secondary"/);
  for (const f of ['pages/settings/SettingsHeader.jsx', 'pages/StatsPage.jsx']) expect(read(f), f).not.toMatch(/variant="settings-action"/);
  const viewer = read('viewers/UniversalViewer.jsx');
  expect(viewer).toContain('<Button variant="chrome" onClick={onPartial}>Show the first part</Button>');
  expect(viewer).toContain('<Button variant="chrome" onClick={extractAll} disabled={Boolean(extraction?.busy)}>Extract all</Button>');
});

it('the settings Save backup button has the secondary look and still exports', async () => {
  const save = vi.spyOn(desktopClient.backup, 'export').mockResolvedValue({});
  render(<SimpleSettings settings={{}} transferSettings={{}} />);
  const exportButton = screen.getByRole('button', { name: 'Save backup...' });
  expect(exportButton.className).toBe('fs-chrome-btn');
  fireEvent.click(exportButton);
  await vi.waitFor(() => expect(save).toHaveBeenCalledTimes(1));
});
