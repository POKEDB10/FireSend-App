import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

// Transfers are queued, limited and retried by the Rust engine (transfer_enqueue_*); the unused JS queue is gone (F7).
it('the unused JS transfer queue is removed and nothing imports it', () => {
  expect(existsSync(join(SRC, 'client/transferQueue.js'))).toBe(false);
  for (const file of ['App.jsx', 'components/ConnectionSidebar.jsx']) {
    expect(readFileSync(join(SRC, file), 'utf8'), file).not.toContain('transferQueue');
  }
});
