// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(() => { cleanup(); localStorage.clear(); document.documentElement.removeAttribute('style'); });

it('picking a theme goes through the theme engine only; themeMode never receives a theme id', async () => {
  const onUpdateSetting = vi.fn();
  const onThemeModeChange = vi.fn();
  render(<SimpleSettings settings={{}} transferSettings={{}} onUpdateSetting={onUpdateSetting} onUpdateTransferSetting={vi.fn()}
    themeMode="default-dark" onThemeModeChange={onThemeModeChange} />);
  fireEvent.click(screen.getByRole('radio', { name: 'FireSend Light' }));
  await waitFor(() => expect(onThemeModeChange).toHaveBeenCalledWith('default-light'));
  expect(onUpdateSetting).not.toHaveBeenCalledWith('themeMode', expect.anything());
});

it('the Theme Studio callback does not write a theme id into themeMode either', () => {
  const src = readFileSync(join(SRC, 'pages/settings/SimpleSettings.jsx'), 'utf8');
  expect(src).not.toMatch(/onUpdateSetting\('themeMode'/);
});
