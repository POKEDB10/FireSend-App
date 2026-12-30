// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

import { DialogProvider } from '../dialogs/DialogProvider.jsx';

const client = vi.hoisted(() => ({ viewer: {}, native: {} }));
vi.mock('../client/appClient.js', () => ({ createAppClient: () => client }));
vi.mock('../services/activityLogger.js', () => ({ activityLogger: { log: vi.fn() } }));
// The code editor is replaced by a plain text box; the viewer only passes value and onChange.
vi.mock('../components/Editor.jsx', () => ({
  default: ({ value, onChange, readOnly }) => <textarea aria-label="Editor" value={value} readOnly={readOnly} onChange={(e) => onChange(e.target.value)} />,
}));
const { default: UniversalViewer } = await import('../viewers/UniversalViewer.jsx');

// Real shapes: types/generated/ViewerOpenPayload.ts, ViewerReadRangePayload.ts, ViewerMaterializeTempPayload.ts.
const meta = (path, viewerKind, size, extra = {}) => ({ source: 'remote', path, name: path.split('/').pop(), extension: path.split('.').pop(), mime: 'text/plain', viewerKind, size, large: false, binary: false, ...extra });
let text = 'hello';
beforeEach(() => {
  text = 'hello';
  Object.assign(client.viewer, {
    open: vi.fn(async (source, path) => meta(path, path.endsWith('.html') ? 'html' : 'text', new TextEncoder().encode(text).length)),
    readRange: vi.fn(async ({ path, offset, length }) => ({ path, offset, totalSize: length, bytes: Array.from(new TextEncoder().encode(text)).slice(0, length), eof: true })),
    save: vi.fn(async ({ content }) => ({ size: new TextEncoder().encode(content).length, mtime: null })),
    materializeTemp: vi.fn(async () => ({ tempId: 't1', path: 'C:/Temp/fs/page.html', size: 5, mime: 'text/html' })),
    cleanupTemp: vi.fn(async () => null),
  });
  client.native.openPath = vi.fn(async () => null);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); delete navigator.clipboard; });

function setup(path = '/srv/notes.txt', props = {}) {
  const onSaved = vi.fn();
  render(<UniversalViewer tabId="tab-1" active file={{ source: 'remote', remotePath: path, name: path.split('/').pop() }} onSaved={onSaved} {...props} />);
  return onSaved;
}
const editor = () => screen.findByLabelText('Editor');
const btn = (name) => screen.getByRole('button', { name });

it('Save is off until the text changes; Save sends the new text, reports it and clears Unsaved', async () => {
  const onSaved = setup();
  expect((await editor()).value).toBe('hello');
  expect(btn('Save (Ctrl+S)').disabled).toBe(true);
  fireEvent.change(await editor(), { target: { value: 'hello world' } });
  expect(screen.getByText('Not saved')).toBeTruthy();
  fireEvent.click(btn('Save (Ctrl+S)'));
  await waitFor(() => expect(onSaved).toHaveBeenCalledWith('tab-1'));
  expect(client.viewer.save).toHaveBeenCalledWith({ source: 'remote', path: '/srv/notes.txt', content: 'hello world', expectedSize: 5 });
  expect(screen.queryByText('Not saved')).toBeNull();
  expect(btn('Save (Ctrl+S)').disabled).toBe(true);
});

it('a failed save keeps the edits on screen and Retry save sends them again', async () => {
  client.viewer.save.mockRejectedValueOnce(new Error('Permission denied'));
  const onSaved = setup();
  fireEvent.change(await editor(), { target: { value: 'changed' } });
  fireEvent.click(btn('Save (Ctrl+S)'));
  expect((await screen.findByRole('alert')).textContent).toMatch(/^Could not save: Permission denied\. Your changes are still here\./);
  expect(screen.queryByText('This file could not be opened')).toBeNull();
  expect((await editor()).value).toBe('changed');
  expect(onSaved).not.toHaveBeenCalled();
  fireEvent.click(btn('Retry save'));
  await waitFor(() => expect(onSaved).toHaveBeenCalledWith('tab-1'));
  expect(client.viewer.save).toHaveBeenLastCalledWith({ source: 'remote', path: '/srv/notes.txt', content: 'changed', expectedSize: 5 });
  expect(screen.queryByRole('alert')).toBeNull();
  expect(client.viewer.open).toHaveBeenCalledTimes(1);
});

it('switching to another tab and back keeps unsaved edits (no reload)', async () => {
  const props = { tabId: 'tab-1', file: { source: 'remote', remotePath: '/srv/notes.txt', name: 'notes.txt' }, onSaved: vi.fn() };
  const { rerender } = render(<UniversalViewer {...props} active />);
  fireEvent.change(await editor(), { target: { value: 'changed' } });
  rerender(<UniversalViewer {...props} active={false} />);
  rerender(<UniversalViewer {...props} active />);
  expect((await editor()).value).toBe('changed');
  expect(screen.getByText('Not saved')).toBeTruthy();
  expect(client.viewer.open).toHaveBeenCalledTimes(1);
});

it('a partial preview is read-only and cannot be saved over the whole file', async () => {
  client.viewer.open.mockImplementation(async (source, path) => meta(path, 'text', 3 * 1024 * 1024, { large: true }));
  setup('/srv/big.log');
  fireEvent.click(await screen.findByRole('button', { name: 'Show the first part' }));
  await screen.findByText(/Read-only: saving it would cut the file off\./);
  const box = await editor();
  expect(box.readOnly).toBe(true);
  fireEvent.change(box, { target: { value: 'cut' } });
  expect(btn('Save (Ctrl+S)').disabled).toBe(true);
  expect(client.viewer.save).not.toHaveBeenCalled();
});

it('a failed load shows the error, and Retry and Reload open the file again', async () => {
  client.viewer.open.mockRejectedValueOnce(new Error('No such file'));
  setup();
  await screen.findByText('No such file');
  expect(screen.getByRole('heading', { name: 'This file could not be opened' })).toBeTruthy();
  fireEvent.click(btn('Retry'));
  expect((await editor()).value).toBe('hello');
  text = 'fresh';
  fireEvent.click(btn('Reload (Ctrl+R)'));
  await waitFor(async () => expect((await editor()).value).toBe('fresh'));
  expect(client.viewer.open).toHaveBeenCalledTimes(3);
});

it('a large file waits for a choice: partial reads the first 2 MiB and says so, full reads it all', async () => {
  const size = 3 * 1024 * 1024;
  client.viewer.open.mockImplementation(async (source, path) => meta(path, 'text', size, { large: true }));
  setup('/srv/big.log');
  await screen.findByText('Large file');
  expect(client.viewer.readRange).not.toHaveBeenCalled();
  fireEvent.click(btn('Show the first part'));
  await screen.findByText(/Partial preview - loaded first 2\.1 MB\./);
  expect(client.viewer.readRange).toHaveBeenLastCalledWith({ source: 'remote', path: '/srv/big.log', offset: 0, length: 2 * 1024 * 1024, profileId: null });
  fireEvent.click(btn('Reload (Ctrl+R)'));
  fireEvent.click(await screen.findByRole('button', { name: 'Download fully' }));
  await waitFor(() => expect(client.viewer.readRange).toHaveBeenLastCalledWith({ source: 'remote', path: '/srv/big.log', offset: 0, length: size, profileId: null }));
  await editor();
  expect(screen.queryByText(/Partial preview/)).toBeNull();
});

it('a JSON file opens exactly as stored; Formatted is an edit (Unsaved) and Raw brings the stored text back', async () => {
  text = '{"a":1,"b":[2]}';
  setup('/srv/conf.json');
  const pretty = JSON.stringify({ a: 1, b: [2] }, null, 2);
  expect((await editor()).value).toBe('{"a":1,"b":[2]}');
  expect(screen.queryByText('Not saved')).toBeNull();
  fireEvent.click(screen.getByTitle('Formatted view'));
  expect((await editor()).value).toBe(pretty);
  expect(screen.getByText('Not saved')).toBeTruthy();
  fireEvent.click(screen.getByTitle('Raw unformatted view'));
  expect((await editor()).value).toBe('{"a":1,"b":[2]}');
  expect(screen.queryByText('Not saved')).toBeNull();
});

it('JSON with big numbers and duplicate keys is shown and saved unchanged', async () => {
  text = '{"id":12345678901234567890,"k":1,"k":2}';
  const onSaved = setup('/srv/ids.json');
  expect((await editor()).value).toBe(text);
  fireEvent.change(await editor(), { target: { value: `${text}\n` } });
  fireEvent.click(btn('Save (Ctrl+S)'));
  await waitFor(() => expect(onSaved).toHaveBeenCalled());
  expect(client.viewer.save).toHaveBeenCalledWith({ source: 'remote', path: '/srv/ids.json', content: `${text}\n`, expectedSize: text.length });
});

it('Formatted and Raw change only the space between the parts of a JSON file', async () => {
  text = '{"id":9007199254740993,"x":1.0,"x":[ ],"s":"a, {b}: \\"c\\"","n":[{"y":[1,-2e3]},{}]}';
  setup('/srv/ids.json');
  await editor();
  fireEvent.click(screen.getByTitle('Formatted view'));
  expect((await editor()).value).toBe(`{
  "id": 9007199254740993,
  "x": 1.0,
  "x": [],
  "s": "a, {b}: \\"c\\"",
  "n": [
    {
      "y": [
        1,
        -2e3
      ]
    },
    {}
  ]
}`);
  fireEvent.change(await editor(), { target: { value: (await editor()).value.replace('1.0', '2') } });
  fireEvent.click(screen.getByTitle('Raw unformatted view'));
  expect((await editor()).value).toBe('{"id":9007199254740993,"x":2,"x":[],"s":"a, {b}: \\"c\\"","n":[{"y":[1,-2e3]},{}]}');
});

it('after a reload finds a large file, the old text cannot be saved over it', async () => {
  let controller;
  render(
    <DialogProvider>
      <UniversalViewer tabId="t" active file={{ source: 'remote', remotePath: '/srv/notes.txt', name: 'notes.txt' }} onRegisterController={(id, value) => { if (value) controller = value; }} />
    </DialogProvider>,
  );
  fireEvent.change(await editor(), { target: { value: 'old text' } });
  client.viewer.open.mockImplementation(async (source, path) => meta(path, 'text', 110 * 1024 * 1024, { large: true }));
  fireEvent.click(btn('Reload (Ctrl+R)'));
  fireEvent.click(await screen.findByRole('button', { name: 'Discard and reload' }));
  await screen.findByText('Large file');
  await act(async () => { await controller.save(); });
  expect(client.viewer.save).not.toHaveBeenCalled();
});

it('the path button copies the full path and says so', async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });
  setup();
  await editor();
  const path = screen.getByTitle('Copy path: /srv/notes.txt');
  expect(path.textContent).toBe('/srv/notes.txt');
  expect(path.lastElementChild.textContent).toBe('/notes.txt');
  fireEvent.click(path);
  await screen.findByText('Path copied!');
  expect(writeText).toHaveBeenCalledWith('/srv/notes.txt');
});

it('File details opens the inspector and changes to Hide file details; Close file details closes it', async () => {
  setup();
  await editor();
  fireEvent.click(btn('File details'));
  expect(btn('Close file details')).toBeTruthy();
  fireEvent.click(btn('Hide file details'));
  expect(screen.queryByRole('button', { name: 'Close file details' })).toBeNull();
  fireEvent.click(btn('File details'));
  fireEvent.click(btn('Close file details'));
  expect(screen.queryByRole('button', { name: 'Close file details' })).toBeNull();
  expect(btn('File details')).toBeTruthy();
});

it('styles the sandboxed Markdown preview with the current app theme and refreshes it', async () => {
  const root = document.documentElement;
  const original = root.getAttribute('style');
  const theme = root.dataset.themeId;
  try {
    root.style.setProperty('--fs-bg', 'black');
    root.style.setProperty('--fs-surface-2', 'gray');
    text = '# Title<script>bad()</script>';
    client.viewer.open.mockResolvedValueOnce(meta('/a.md', 'markdown', text.length));
    setup('/a.md');
    const frame = await screen.findByTitle('Markdown preview');
    await waitFor(() => expect(frame.srcdoc).toContain('<h1>Title</h1>'));
    expect(frame.srcdoc).not.toContain('<script');
    expect(frame.getAttribute('sandbox')).toBe('');
    expect(frame.srcdoc).toContain('background: black');
    expect(frame.srcdoc).toContain('background: gray');
    root.style.setProperty('--fs-bg', 'white');
    root.dataset.themeId = 'test-light';
    await waitFor(() => expect(frame.srcdoc).toContain('background: white'));
    expect(frame.srcdoc).toContain('<h1>Title</h1>');
  } finally {
    if (original == null) root.removeAttribute('style');
    else root.setAttribute('style', original);
    if (theme == null) delete root.dataset.themeId;
    else root.dataset.themeId = theme;
  }
});

it('an HTML file switches between Raw and Rendered, and Open in browser opens a temp copy', async () => {
  text = '<p>hi</p>';
  setup('/srv/page.html');
  expect((await editor()).value).toBe('<p>hi</p>');
  const seg = within(document.querySelector('.fs-viewer-segment'));
  fireEvent.click(seg.getByRole('button', { name: 'Rendered' }));
  expect(screen.getByTitle('HTML Preview').getAttribute('srcdoc')).toBe('<p>hi</p>');
  expect(screen.queryByLabelText('Editor')).toBeNull();
  fireEvent.click(seg.getByRole('button', { name: 'Raw' }));
  expect((await editor()).value).toBe('<p>hi</p>');
  fireEvent.click(seg.getByRole('button', { name: 'Open in browser' }));
  await waitFor(() => expect(client.native.openPath).toHaveBeenCalledWith('C:/Temp/fs/page.html'));
  expect(client.viewer.materializeTemp).toHaveBeenCalledWith('remote', '/srv/page.html', null);
});

// Extract all writes next to a local archive: a POSIX path keeps its leading slash, a drive path stays Windows style.
async function extractAllFrom(localPath) {
  client.viewer.open = vi.fn(async (source, path) => ({ ...meta(path, 'archive', 10), source }));
  client.archive = { open: vi.fn(async () => ({ entries: [] })), extract: vi.fn(async () => null) };
  render(<UniversalViewer tabId="tab-1" active file={{ source: 'local', localPath, name: 'a.zip' }} />);
  fireEvent.click(await screen.findByRole('button', { name: 'Extract all' }));
  await waitFor(() => expect(client.archive.extract).toHaveBeenCalled());
  return client.archive.extract.mock.calls[0][0];
}

it('Extract all on a local Linux archive extracts into its own folder', async () => {
  expect(await extractAllFrom('/home/u/a.zip')).toMatchObject({ source: 'local', destinationSource: 'local', destination: '/home/u' });
});

it('Extract all on a local Windows archive extracts into its own folder', async () => {
  expect(await extractAllFrom(String.raw`C:\data\a.zip`)).toMatchObject({ destination: String.raw`C:\data` });
});

it('a large PDF offers only Download fully: a 2 MiB partial of a PDF cannot be opened', async () => {
  client.viewer.open.mockImplementation(async (source, path) => meta(path, 'pdf', 200 * 1024 * 1024, { large: true, mime: 'application/pdf' }));
  setup('/srv/manual.pdf');
  await screen.findByText('Large file');
  expect(screen.queryByRole('button', { name: 'Show the first part' })).toBeNull();
  expect(screen.getByRole('button', { name: 'Download fully' })).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/first part/);
  expect(client.viewer.readRange).not.toHaveBeenCalled();
});

it('a film on this PC plays from where it is: no copy, no question, nothing to clean up', async () => {
  const film = String.raw`C:\films\a.mkv`;
  window.__TAURI_INTERNALS__ = { convertFileSrc: (path) => `asset://${path}` };
  try {
    client.viewer.open.mockImplementation(async (source, path) => ({ ...meta(path, 'video', 4_060_000_000, { large: true, mtime: 7 }), source }));
    client.viewer.materializeTemp.mockResolvedValue({ tempId: '', path: film, size: 4_060_000_000, mime: 'video/x-matroska' });
    const page = render(<UniversalViewer tabId="tab-1" active file={{ source: 'local', localPath: film, name: 'a.mkv' }} />);
    await waitFor(() => expect(document.querySelector('video')).not.toBeNull());
    expect(document.body.innerHTML).toContain('a.mkv?7');
    expect(screen.queryByText('Large file')).toBeNull();
    expect(client.viewer.readRange).not.toHaveBeenCalled();
    page.unmount();
    expect(client.viewer.cleanupTemp).not.toHaveBeenCalled();
  } finally {
    delete window.__TAURI_INTERNALS__;
  }
});

it('a large text on this PC is opened, not downloaded', async () => {
  client.viewer.open.mockImplementation(async (source, path) => ({ ...meta(path, 'text', 200 * 1024 * 1024, { large: true }), source }));
  render(<UniversalViewer tabId="tab-1" active file={{ source: 'local', localPath: '/home/u/a.log', name: 'a.log' }} />);
  await screen.findByText('Large file');
  expect(btn('Open whole file')).toBeTruthy();
  expect(document.body.textContent).not.toMatch(/Download/);
});

it.each([['/srv/clip.mkv', 'video', 'video'], ['/srv/song.wma', 'audio', 'audio'], ['/srv/broken.png', 'image', 'img']])(
  'a %s that cannot play says so and offers the system app', async (path, kind, tag) => {
    const created = URL.createObjectURL;
    URL.createObjectURL = vi.fn(() => 'blob:media');
    URL.revokeObjectURL = URL.revokeObjectURL || vi.fn();
    try {
      client.viewer.open.mockImplementation(async (source, p) => meta(p, kind, 5));
      setup(path);
      await waitFor(() => expect(document.querySelector(tag)).not.toBeNull());
      fireEvent.error(document.querySelector(tag));
      expect((await screen.findByRole('alert')).textContent).toMatch(/can't show this file here/);
      fireEvent.click(btn('Open with system app'));
      await waitFor(() => expect(client.native.openPath).toHaveBeenCalledWith('C:/Temp/fs/page.html'));
      expect(client.viewer.materializeTemp).toHaveBeenCalledWith('remote', path, null);
    } finally {
      URL.createObjectURL = created;
    }
  },
);

it.each([['/srv/empty.pdf', 'pdf'], ['/srv/empty.csv', 'spreadsheet'], ['/srv/empty.png', 'image'], ['/srv/empty.bin', 'hex']])(
  'an empty %s says it is empty instead of failing or drawing a blank pane', async (path, kind) => {
    client.viewer.open.mockImplementation(async (source, p) => meta(p, kind, 0));
    setup(path);
    expect((await screen.findByRole('status')).textContent).toBe('This file is empty (0 bytes).');
    expect(client.viewer.readRange).not.toHaveBeenCalled();
  },
);

it('an empty text file opens in the editor so it can be written', async () => {
  text = '';
  setup('/srv/new.txt');
  expect((await editor()).value).toBe('');
  expect(screen.queryByText('This file is empty (0 bytes).')).toBeNull();
});

it('a CRLF file shows plain lines, is not Unsaved on open, and saves back with CRLF', async () => {
  text = 'a\r\nb\r\n';
  const onSaved = setup('/srv/win.txt');
  expect((await editor()).value).toBe('a\nb\n');
  expect(screen.queryByText('Not saved')).toBeNull();
  fireEvent.change(await editor(), { target: { value: 'a\nb\nc\n' } });
  fireEvent.click(btn('Save (Ctrl+S)'));
  await waitFor(() => expect(onSaved).toHaveBeenCalled());
  expect(client.viewer.save).toHaveBeenCalledWith({ source: 'remote', path: '/srv/win.txt', content: 'a\r\nb\r\nc\r\n', expectedSize: 6 });
});

it('a UTF-8 BOM stays in the text, so saving writes it back', async () => {
  text = '\uFEFFhi';
  const onSaved = setup('/srv/bom.txt');
  expect((await editor()).value).toBe('\uFEFFhi');
  fireEvent.change(await editor(), { target: { value: '\uFEFFhi!' } });
  fireEvent.click(btn('Save (Ctrl+S)'));
  await waitFor(() => expect(onSaved).toHaveBeenCalled());
  expect(client.viewer.save).toHaveBeenCalledWith({ source: 'remote', path: '/srv/bom.txt', content: '\uFEFFhi!', expectedSize: 5 });
});

it.each([['Latin-1', [0x63, 0x61, 0x66, 0xe9]], ['UTF-16', [0xff, 0xfe, 0x68, 0x00, 0x69, 0x00]]])(
  'a %s file opens read-only with a note, so saving cannot change its bytes', async (label, bytes) => {
    client.viewer.open.mockImplementation(async (source, p) => meta(p, 'text', bytes.length));
    client.viewer.readRange.mockImplementation(async ({ path, offset, length }) => ({ path, offset, totalSize: length, bytes: bytes.slice(0, length), eof: true }));
    setup('/srv/old.txt');
    await screen.findByText(/This file is not UTF-8 text, so it opens read-only/);
    const box = await editor();
    expect(box.readOnly).toBe(true);
    fireEvent.change(box, { target: { value: 'x' } });
    expect(btn('Save (Ctrl+S)').disabled).toBe(true);
  },
);

it('a large file offers a partial preview only where one works', async () => {
  client.viewer.open = vi.fn(async (source, path) => meta(path, path.endsWith('.mp4') ? 'video' : 'text', 300 * 1024 * 1024, { large: true }));
  setup('/srv/clip.mp4');
  expect(await screen.findByText('Large file')).toBeTruthy();
  expect(screen.queryByRole('button', { name: 'Show the first part' })).toBeNull();
  expect(btn('Download fully')).toBeTruthy();
  cleanup();
  setup('/srv/server.log');
  expect(await screen.findByRole('button', { name: 'Show the first part' })).toBeTruthy();
});

it('leaving a file stops reading it', async () => {
  const MiB = 1024 * 1024;
  let releaseA;
  client.viewer.open = vi.fn(async (source, path) => meta(path, 'text', path.endsWith('a.txt') ? 40 * MiB : 3));
  client.viewer.readRangeBin = vi.fn(({ path, length }) => (path.endsWith('a.txt')
    ? new Promise((resolve) => { releaseA = () => resolve({ totalSize: 40 * MiB, bytes: new Uint8Array(length) }); })
    : Promise.resolve({ totalSize: 3, bytes: new TextEncoder().encode('BBB') })));
  const props = { tabId: 'tab-1', active: true, onSaved: vi.fn() };
  const { rerender } = render(<UniversalViewer {...props} file={{ source: 'remote', remotePath: '/srv/a.txt', name: 'a.txt' }} />);
  await waitFor(() => expect(releaseA).toBeTypeOf('function'));
  rerender(<UniversalViewer {...props} file={{ source: 'remote', remotePath: '/srv/b.txt', name: 'b.txt' }} />);
  expect((await editor()).value).toBe('BBB');
  releaseA();
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(client.viewer.readRangeBin.mock.calls.filter(([request]) => request.path === '/srv/a.txt')).toHaveLength(1);
  delete client.viewer.readRangeBin;
});

it.each([
  [5000, 'Showing the first 1,000 of 5,000 rows.'],
  [12000, 'Showing the first 1,000 of more than 10,000 rows. Sorting covers the first 10,000.'],
])('a CSV with %i rows says how many rows the table shows', async (count, notice) => {
  text = ['name,size', ...Array.from({ length: count }, (_, i) => `file${i},${i}`)].join('\n');
  client.viewer.open = vi.fn(async (source, path) => meta(path, 'spreadsheet', new TextEncoder().encode(text).length));
  setup('/srv/list.csv');
  expect((await screen.findByRole('status')).textContent).toBe(notice);
  expect(document.querySelectorAll('.fs-viewer-table tbody tr')).toHaveLength(1000);
});

it('an old binary Office file says it does not open here and offers the system app and hex', async () => {
  text = 'OLE-ish bytes';
  client.viewer.open = vi.fn(async (source, path) => meta(path, 'spreadsheet', new TextEncoder().encode(text).length));
  setup('/srv/budget.xls');
  expect((await screen.findByRole('alert')).textContent).toMatch(/^FireSend can't preview this file here\. Older Office files/);
  fireEvent.click(btn('Show as hex'));
  expect(await screen.findByText('00000000')).toBeTruthy();
  expect(screen.queryByRole('alert')).toBeNull();
});

it.each(['/srv/sheet.xlsx', '/srv/slides.pptx', '/srv/notes.odt'])('a damaged %s shows one failure state with a way out', async (path) => {
  text = 'not a zip file';
  const kind = { xlsx: 'spreadsheet', pptx: 'pptx', odt: 'office-open' }[path.split('.').pop()];
  client.viewer.open = vi.fn(async (source, p) => meta(p, kind, new TextEncoder().encode(text).length));
  setup(path);
  expect((await screen.findByRole('alert', {}, { timeout: 4000 })).textContent).toMatch(/It may be damaged/);
  fireEvent.click(btn('Open with system app'));
  await waitFor(() => expect(client.native.openPath).toHaveBeenCalledWith('C:/Temp/fs/page.html'));
});

it('a small text that came with the answer is not read a second time', async () => {
  client.viewer.open = vi.fn(async (source, path) => meta(path, 'text', 5, { content: [104, 101, 108, 108, 111] }));
  setup();
  expect((await editor()).value).toBe('hello');
  expect(client.viewer.readRange).not.toHaveBeenCalled();
});

it('a file the server sent only in part cannot be saved over the whole one', async () => {
  client.viewer.open = vi.fn(async (source, path) => meta(path, 'text', 9000));
  setup();
  expect((await editor()).readOnly).toBe(true);
  expect(screen.getByText(/^The server sent only 5 .* of 9/)).toBeTruthy();
});

it('a small JSON file with thousands of levels does not grow beyond the memory', async () => {
  text = `${'['.repeat(5000)}0${']'.repeat(5000)}`;
  setup('/srv/deep.json');
  await editor();
  fireEvent.click(screen.getByTitle('Formatted view'));
  const { value } = await editor();
  expect(value.startsWith('[\n  [\n    [')).toBe(true);
  expect(value.length).toBeLessThan(1_000_000);
});
