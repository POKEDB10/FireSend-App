// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';
import { SETTINGS_FIELDS } from '../pages/settings/settingsSchema.js';

afterEach(cleanup);

it('the host key policy offers no option that disables host key checking', () => {
  expect(SETTINGS_FIELDS.filter((f) => /host.?key/i.test(`${f.key} ${f.label}`))).toEqual([]);
});

it('the Advanced SSH settings omit the unwired host key policy', () => {
  const { rerender } = render(<AdvancedSettings settings={{}} transferSettings={{}} />);
  expect(screen.queryByRole('button', { name: 'SSH & Key Exchange' })).toBeNull();
  rerender(<AdvancedSettings settings={{}} transferSettings={{}} searchQuery="Host Key Checking Policy" />);
  expect(screen.queryByRole('group', { name: 'Host Key Verification' })).toBeNull();
  expect(screen.queryByLabelText('Host Key Checking Policy')).toBeNull();
  expect(screen.queryByText(/^Host Key Checking Policy/)).toBeNull();
  expect(screen.getByText('No setting matches “Host Key Checking Policy”.')).toBeTruthy();
});
