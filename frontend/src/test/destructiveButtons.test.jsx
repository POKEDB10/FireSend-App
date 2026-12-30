// @vitest-environment jsdom
import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import { BUTTON_VARIANTS, ICON_BUTTON_VARIANTS } from '../components/ui/buttonVariants.js';
import { AdvancedSettings } from '../pages/settings/AdvancedSettings.jsx';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
afterEach(cleanup);

it('the settings Factory reset button uses the destructive chrome style', () => {
  render(<AdvancedSettings settings={{}} transferSettings={{}} onUpdateSetting={vi.fn()} onUpdateTransferSetting={vi.fn()} />);
  const reset = screen.getByRole('button', { name: 'Factory reset...' });
  expect(reset.className).toBe('fs-chrome-btn fs-chrome-btn--danger');
});

it('every button look in the variant table is used somewhere', () => {
  const jsx = readdirSync(SRC, { recursive: true }).filter((f) => f.endsWith('.jsx') && !f.startsWith('test'))
    .map((f) => readFileSync(join(SRC, f), 'utf8')).join('\n');
  for (const name of [...Object.keys(BUTTON_VARIANTS), ...Object.keys(ICON_BUTTON_VARIANTS)]) expect(jsx, name).toContain(`variant="${name}"`);
});
