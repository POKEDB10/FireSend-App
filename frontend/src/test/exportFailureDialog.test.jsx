// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { desktopClient } from '../client/desktopClient.js';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('a failed export is reported in the app dialog, not a browser alert', async () => {
  const nativeAlert = vi.spyOn(window, 'alert').mockImplementation(() => {});
  vi.spyOn(desktopClient.backup, 'export').mockRejectedValue(new Error('disk is full'));
  render(
    <DialogProvider>
      <SimpleSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} />
    </DialogProvider>,
  );
  fireEvent.click(screen.getByRole('button', { name: 'Save backup...' }));
  await screen.findByText('Export failed');
  expect(screen.getByText('disk is full')).toBeTruthy();
  expect(nativeAlert).not.toHaveBeenCalled();
});
