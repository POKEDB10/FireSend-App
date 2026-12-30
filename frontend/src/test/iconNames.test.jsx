// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

it('icon-only buttons that had no name now have one', () => {
  const cases = [
    ['components/BookmarksBar.jsx', /<IconButton variant="icon" aria-label="Cancel" title="Cancel" onClick=\{\(\) => setIsAdding\(false\)\}/],
    ['components/ImportSshConfigModal.jsx', /<IconButton variant="icon" aria-label="Close" title="Close" onClick=\{onClose\}/],
    ['components/ProfilePicker.jsx', /<IconButton\s+aria-label="Close"\s+onClick=\{\(\) => setOpen\(false\)\}/],
    ['components/ProfilePicker.jsx', /<IconButton\s+aria-label="Dismiss error"\s+onClick=\{\(\) => setError\(''\)\}/],
    ['components/shell/ActivityTab.jsx', /<IconButton variant="icon" aria-label="Clear search" title="Clear search" onClick=\{\(\) => setSearch\(''\)\}/],
    ['components/IntegrityRecheckModal.jsx', /<IconButton variant="icon" aria-label="Close" title="Close" onClick=\{onClose\}>/],
  ];
  for (const [f, re] of cases) expect(read(f), f).toMatch(re);
});

it('icon-only buttons named only by a tooltip carry the same text as their accessible name', () => {
  const cases = [
    ['components/BookmarksBar.jsx', 'Unpin'],
    ['components/ConnectionSidebar.jsx', 'Collapse sidebar'],
    ['components/ConnectionSidebar.jsx', 'Disconnect'],
    ['components/ConnectionSidebar.jsx', 'Close'],
    ['components/RemoteEditorWorkspace.jsx', 'Close tab (Ctrl+W)'],
    ['components/shell/TopChrome.jsx', 'Refresh both lists'],
    ['components/SyncReviewModal.jsx', 'Close comparison'],
    ['viewers/MetadataInspector.jsx', 'Close file details'],
  ];
  for (const [f, title] of cases) expect(read(f), `${f}: ${title}`).toContain(`aria-label="${title}" title="${title}"`);
  expect(read('pages/settings/SettingsHeader.jsx')).toContain('title="Close settings (Esc)" aria-label="Close settings"');
});
