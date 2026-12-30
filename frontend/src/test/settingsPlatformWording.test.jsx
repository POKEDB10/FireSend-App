// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { act, cleanup, render, screen, within } from '@testing-library/react';
import { resetPlatformCacheForTests } from '../hooks/usePlatform.js';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';

const trayHelp = 'Needs a system tray (most desktops have one; GNOME needs the AppIndicator extension). Without one, closing minimizes FireSend while transfers run and quits when idle.';

afterEach(() => {
  cleanup();
  resetPlatformCacheForTests();
});

it.each(['linux', 'windows', ''])('shows Simple tray help only on Linux (%j)', async (os) => {
  const platform = vi.fn().mockResolvedValue(os);
  render(<SimpleSettings client={{ system: { platform } }} settings={{}} transferSettings={{}} />);
  await act(async () => {});
  expect(platform).toHaveBeenCalledOnce();
  const row = screen.getByLabelText('Keep running in the tray when closed').closest('.fs-settings-row');
  expect(Boolean(within(row).queryByText(trayHelp))).toBe(os === 'linux');
});

it.each(['linux', 'windows', ''])('shows Advanced tray help only on Linux (%j)', async (os) => {
  const platform = vi.fn().mockResolvedValue(os);
  render(<AdvancedSettings client={{ system: { platform } }} settings={{}} transferSettings={{}} />);
  await act(async () => {});
  expect(platform).toHaveBeenCalledOnce();
  const row = screen.getByLabelText('Keep running in the tray when closed').closest('.fs-settings-row');
  expect(Boolean(within(row).queryByText(trayHelp))).toBe(os === 'linux');
});
