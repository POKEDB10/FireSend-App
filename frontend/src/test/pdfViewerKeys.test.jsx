// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { getDocument } from 'pdfjs-dist';
import { PdfViewer } from '../viewers/PdfViewer.jsx';
import UniversalViewer from '../viewers/UniversalViewer.jsx';
import { mockInvoke } from './setup.js';

vi.mock('pdfjs-dist', () => ({
  GlobalWorkerOptions: {},
  getDocument: vi.fn(),
  PDFDataRangeTransport: class {
    onDataRange = vi.fn();
  },
}));
vi.mock('pdfjs-dist/build/pdf.worker.min.mjs?url', () => ({ default: 'pdf.worker.js' }));

const pageNumber = () => screen.getByRole('spinbutton', { name: 'Page number' });
const pdfBytes = new Uint8Array([37, 80, 68, 70]);
const pdfSize = 120 * 1024 * 1024;
const chunkSize = 1024 * 1024;
let page;
let doc;
let destroy;

beforeEach(() => {
  page = {
    getViewport: ({ scale, rotation }) => ({ width: 600 * scale, height: 800 * scale, scale, rotation }),
    render: vi.fn(() => ({ promise: Promise.resolve(), cancel: vi.fn() })),
  };
  doc = { numPages: 5, getPage: vi.fn(async () => page) };
  destroy = vi.fn(async () => {});
  getDocument.mockReset().mockReturnValue({ promise: Promise.resolve(doc), destroy });
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({});
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it('navigates, zooms, and rotates from the focusable PDF viewport', async () => {
  render(<PdfViewer bytes={pdfBytes} />);
  const viewport = await screen.findByLabelText('PDF page');
  viewport.focus();
  expect(document.activeElement).toBe(viewport);

  for (const [key, number] of [
    ['PageDown', 2], ['End', 5], ['k', 4], ['Home', 1],
    ['ArrowRight', 2], ['j', 3], ['ArrowLeft', 2], ['PageUp', 1],
  ]) {
    fireEvent.keyDown(viewport, { key });
    expect(pageNumber().valueAsNumber).toBe(number);
  }

  for (const [key, label] of [['+', '120%'], ['=', '140%'], ['-', '120%'], ['0', 'Fit width']]) {
    fireEvent.keyDown(viewport, { key });
    expect(screen.getByText(label)).toBeTruthy();
  }
  fireEvent.keyDown(viewport, { key: 'r' });
  await waitFor(() => expect(page.render.mock.lastCall[0].viewport.rotation).toBe(90));
});

it('commits page numbers on Enter or blur, clamps them, and resets invalid entries', async () => {
  render(<PdfViewer bytes={pdfBytes} />);
  const input = await screen.findByRole('spinbutton', { name: 'Page number' });
  expect(input.min).toBe('1');
  expect(input.max).toBe('5');
  fireEvent.keyDown(input, { key: 'End' });
  expect(input.valueAsNumber).toBe(1);

  for (const [value, number] of [['4', 4], ['9', 5], ['x', 5]]) {
    fireEvent.change(input, { target: { value } });
    fireEvent.keyDown(input, { key: 'Enter' });
    expect(input.valueAsNumber).toBe(number);
  }
  fireEvent.change(input, { target: { value: '0' } });
  fireEvent.blur(input);
  expect(input.valueAsNumber).toBe(1);
});

it('feeds the first chunk and subsequent requested ranges to pdf.js, then ignores late chunks', async () => {
  const read = vi.fn(async (begin, end) => new Uint8Array(end - begin));
  const { unmount } = render(<PdfViewer rangeLoader={{ size: pdfSize, read }} />);

  expect(screen.getByText('Opening PDF (125.8 MB)...')).toBeTruthy();
  await screen.findByLabelText('PDF page');
  expect(read).toHaveBeenNthCalledWith(1, 0, chunkSize);
  const [{ range }] = getDocument.mock.lastCall;
  expect(getDocument).toHaveBeenCalledWith(expect.objectContaining({
    range,
    rangeChunkSize: chunkSize,
    disableAutoFetch: true,
    disableStream: true,
  }));

  await range.requestDataRange(0, 10);
  expect(read).toHaveBeenNthCalledWith(2, 0, 10);
  expect(range.onDataRange).toHaveBeenCalledExactlyOnceWith(0, new Uint8Array(10));

  let finishRead;
  read.mockImplementationOnce(() => new Promise((resolve) => { finishRead = resolve; }));
  const pending = range.requestDataRange(chunkSize, chunkSize + 10);
  unmount();
  expect(destroy).toHaveBeenCalledTimes(1);
  finishRead(new Uint8Array(10));
  await pending;
  expect(range.onDataRange).toHaveBeenCalledTimes(1);
});

it('opens a large PDF with a binary IPC range without waiting for confirmation', async () => {
  const path = '/srv/manual.pdf';
  const buffer = new ArrayBuffer(8 + chunkSize);
  new DataView(buffer).setBigUint64(0, BigInt(pdfSize), true);
  mockInvoke
    .mockResolvedValueOnce({ ok: true, data: { viewerKind: 'pdf', size: pdfSize, large: true } })
    .mockResolvedValueOnce(buffer);
  render(<UniversalViewer active tabId="pdf" file={{ source: 'remote', path, name: 'manual.pdf' }} />);

  await screen.findByLabelText('PDF page');
  expect(screen.queryByText('Large file')).toBeNull();
  expect(mockInvoke.mock.calls).toEqual([
    ['viewer_open', { input: { source: 'remote', path } }],
    ['viewer_read_range_bin', { input: { source: 'remote', path, offset: 0, length: chunkSize } }],
  ]);
});

it('shows a range error once and destroys the loading task', async () => {
  const read = vi.fn(async (begin, end) => new Uint8Array(end - begin));
  const log = vi.spyOn(console, 'error').mockImplementation(() => {});
  render(<PdfViewer rangeLoader={{ size: pdfSize, read }} />);
  await screen.findByLabelText('PDF page');
  const [{ range }] = getDocument.mock.lastCall;
  read.mockRejectedValue('No active connection');

  await act(async () => Promise.all([range.requestDataRange(chunkSize, chunkSize + 10), range.requestDataRange(2 * chunkSize, 2 * chunkSize + 10)]));

  expect(screen.getByText('No active connection')).toBeTruthy();
  expect(log).toHaveBeenCalledTimes(1);
  expect(destroy).toHaveBeenCalledTimes(1);
});

it('cancels an in-progress render and skips drawing a stale page that resolves late', async () => {
  const cancel = vi.fn();
  page.render.mockReturnValueOnce({ promise: new Promise(() => {}), cancel });
  let finishPage;
  doc.getPage.mockImplementationOnce(async () => page)
    .mockImplementationOnce(() => new Promise((resolve) => { finishPage = resolve; }));
  render(<PdfViewer bytes={pdfBytes} />);
  const viewport = await screen.findByLabelText('PDF page');
  await waitFor(() => expect(page.render).toHaveBeenCalledTimes(1));

  fireEvent.keyDown(viewport, { key: 'PageDown' });
  expect(cancel).toHaveBeenCalledTimes(1);
  fireEvent.keyDown(viewport, { key: 'End' });
  await waitFor(() => expect(page.render).toHaveBeenCalledTimes(2));
  const stalePage = { ...page, render: vi.fn() };
  await act(async () => finishPage(stalePage));

  expect(doc.getPage).toHaveBeenLastCalledWith(5);
  expect(stalePage.render).not.toHaveBeenCalled();
});
