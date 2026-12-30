// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { SimpleSettings } from '../pages/settings/SimpleSettings.jsx';
import { PERFORMANCE_PRESETS } from '../pages/settings/settingsSchema.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('each speed button applies its preset and only the active description appears below the label', () => {
  const onApplyPreset = vi.fn();
  render(<SimpleSettings settings={{}} transferSettings={PERFORMANCE_PRESETS[0].transfers} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} onApplyPreset={onApplyPreset} />);
  expect(PERFORMANCE_PRESETS.filter((p) => p.badge)).toEqual([]);
  expect(screen.queryByText(/Multi-Stream/i)).toBeNull();
  expect(screen.queryByText(/Battery Saver/i)).toBeNull();
  const speed = screen.getByRole('group', { name: 'Transfer speed' });
  for (const preset of PERFORMANCE_PRESETS) {
    const button = within(speed).getByRole('button', { name: preset.label });
    expect(button.title).toBe(preset.description);
    if (preset !== PERFORMANCE_PRESETS[0]) expect(screen.queryByText(preset.description)).toBeNull();
    fireEvent.click(button);
    expect(onApplyPreset).toHaveBeenLastCalledWith(preset);
  }
  expect(within(speed.closest('.fs-settings-row')).getByText(PERFORMANCE_PRESETS[0].description).tagName).toBe('P');
});

it('the preset description uses the shared dim help text without a badge', () => {
  const css = readFileSync(join(SRC, 'index.css'), 'utf8');
  const rules = [...css.matchAll(/(^|\n)\.fs-settings-group p,\s*\.fs-settings-empty\s*\{([^}]*)\}/g)].map((m) => m[2]);
  expect(rules).toHaveLength(1);
  expect(rules[0]).not.toMatch(/background|border|padding|text-transform|letter-spacing|font-weight/);
  expect(rules[0]).toMatch(/color:\s*var\(--fs-text-dim\)/);
  expect(css).not.toMatch(/\.fs-settings-preset-tile__badge/);
});
