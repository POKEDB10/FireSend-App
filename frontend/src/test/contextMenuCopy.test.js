import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');

it('remote context menu items are sentence case with plain names', () => {
  const src = read('components/FileBrowser.jsx');
  for (const old of ['New Folder', 'New File', 'Upload Files Here', 'Upload Folder Here', 'Remote Upload from URL...',
    'Download As Archive...', 'Compress To Archive...', 'Extract Here', 'Copy On Server', 'Copy To Relay', 'Batch Rename (',
    'Permissions & Attributes (chmod/chown)...', 'Recheck Integrity (Torrent-style)...', "'Open Folder'", "'Browse Archive'",
    "'Open in Viewer'"]) {
    expect(src, old).not.toContain(old);
  }
  for (const label of ['New folder', 'New file', 'Upload files here', 'Upload folder here', 'Upload from a web address...',
    'Download as archive...', 'Compress to archive...', 'Extract here', 'Copy on server', 'Copy to second server',
    'Rename files ({contextTargets.length})...', 'Permissions and owner...', 'Compare with the server...', "'Open folder'", "'Browse archive'", "'Open in viewer'"]) {
    expect(src, label).toContain(label);
  }
});

it('local context menu items are sentence case', () => {
  const src = read('components/LocalBrowser.jsx');
  for (const old of ['Open With System App', 'New Folder', 'New File', 'Reveal In Explorer', 'Batch Rename (', "'Open Folder'", "'Open in Viewer'"]) {
    expect(src, old).not.toContain(old);
  }
  expect(read('hooks/usePlatform.js')).toContain("fileManager: 'Explorer'");
  expect(src).toContain('const revealLabel = `Show in ${fileManager}`');
  for (const label of ['Open with system app', 'New folder', 'New file', '{revealLabel}',
    'Rename files ({contextTargets.length})...', "'Open folder'", "'Open in viewer'"]) {
    expect(src, label).toContain(label);
  }
});

it('the relay server is called the second server everywhere', () => {
  const sidebar = read('components/ConnectionSidebar.jsx');
  expect(sidebar).not.toContain('Relay copy target');
  expect(sidebar).not.toContain('Relay target');
  expect(sidebar).toContain("Copy between two servers{relayCreds ? ' - connected' : ''}");
  expect(sidebar).toContain('choose "Copy to second server"');
});
