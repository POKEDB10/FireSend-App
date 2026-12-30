// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';

// pdf.js is replaced by a 3-page fake document; the viewer only uses getDocument, getPage, getViewport and render.
const pdf = vi.hoisted(() => ({ getDocument: null }));
vi.mock('pdfjs-dist', () => ({ GlobalWorkerOptions: {}, getDocument: (...args) => pdf.getDocument(...args) }));
vi.mock('pdfjs-dist/build/pdf.worker.min.mjs?url', () => ({ default: 'pdf.worker.js' }));
const { default: PdfViewer, PDFJS_RESOURCES } = await import('../viewers/PdfViewer.jsx');

let page;
let doc;
beforeEach(() => {
  page = {
    getViewport: vi.fn(({ scale, rotation }) => ({ width: 600 * scale, height: 800 * scale, scale, rotation })),
    render: vi.fn(() => ({ promise: Promise.resolve(), cancel: vi.fn() })),
  };
  doc = { numPages: 3, getPage: vi.fn(async () => page) };
  pdf.getDocument = vi.fn(() => ({ promise: Promise.resolve(doc) }));
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue({});
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

const btn = (name) => screen.getByRole('button', { name });
const lastViewport = () => page.render.mock.calls.at(-1)[0].viewport;
const open = async (props = { bytes: new Uint8Array([37, 80, 68, 70]) }) => {
  render(<PdfViewer {...props} />);
  await screen.findByText('Page 1 of 3');
  await waitFor(() => expect(page.render).toHaveBeenCalled());
};

it('opens the bytes it is given and draws page 1, with Previous off', async () => {
  await open();
  expect(pdf.getDocument).toHaveBeenCalledWith({ data: expect.any(ArrayBuffer), ...PDFJS_RESOURCES });
  expect(doc.getPage).toHaveBeenLastCalledWith(1);
  expect(btn('Previous Page').disabled).toBe(true);
  expect(btn('Next Page').disabled).toBe(false);
});

it('Next and Previous turn pages and stop at the ends', async () => {
  await open();
  fireEvent.click(btn('Next Page'));
  await screen.findByText('Page 2 of 3');
  await waitFor(() => expect(doc.getPage).toHaveBeenLastCalledWith(2));
  fireEvent.click(btn('Next Page'));
  await screen.findByText('Page 3 of 3');
  expect(btn('Next Page').disabled).toBe(true);
  fireEvent.click(btn('Previous Page'));
  await screen.findByText('Page 2 of 3');
});

it('Zoom In and Zoom Out step by 20 percent and leave Fit width; Fit width goes back', async () => {
  await open();
  expect(screen.getByText('Fit width')).toBeTruthy();
  fireEvent.click(btn('Zoom In (+)'));
  await screen.findByText('120%');
  await waitFor(() => expect(lastViewport().scale).toBe(1.2));
  fireEvent.click(btn('Zoom Out (-)'));
  fireEvent.click(btn('Zoom Out (-)'));
  await screen.findByText('80%');
  fireEvent.click(btn('Fit width'));
  await screen.findByText('Fit width');
  expect(screen.queryByText('80%')).toBeNull();
});

it('Rotate draws the page a quarter turn further each time', async () => {
  await open();
  const rotate = screen.getByRole('button', { name: /^Rotate 90/ });
  fireEvent.click(rotate);
  await waitFor(() => expect(lastViewport().rotation).toBe(90));
  fireEvent.click(rotate);
  await waitFor(() => expect(lastViewport().rotation).toBe(180));
});

it('a blob link is opened by URL; no data or a broken file shows the error', async () => {
  await open({ blobUrl: 'blob:doc' });
  expect(pdf.getDocument).toHaveBeenCalledWith({ url: 'blob:doc', ...PDFJS_RESOURCES });
  cleanup();
  vi.spyOn(console, 'error').mockImplementation(() => {});
  render(<PdfViewer />);
  await screen.findByText('Failed to load PDF');
  expect(screen.getByText('No PDF data provided')).toBeTruthy();
  cleanup();
  pdf.getDocument = vi.fn(() => ({ promise: Promise.reject(new Error('Invalid PDF structure')) }));
  render(<PdfViewer blobUrl="blob:bad" />);
  await screen.findByText('Invalid PDF structure');
});

it('pdf.js gets the app-served character maps, standard fonts and image decoders, with eval off', async () => {
  const { existsSync, readdirSync } = await import('node:fs');
  const { dirname, join } = await import('node:path');
  const { fileURLToPath } = await import('node:url');
  const pub = join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'public', 'pdfjs');
  expect(PDFJS_RESOURCES.cMapUrl).toMatch(/\/pdfjs\/cmaps\/$/);
  expect(PDFJS_RESOURCES.standardFontDataUrl).toMatch(/\/pdfjs\/standard_fonts\/$/);
  expect(PDFJS_RESOURCES.wasmUrl).toMatch(/\/pdfjs\/wasm\/$/);
  expect(PDFJS_RESOURCES).toMatchObject({ cMapPacked: true, isEvalSupported: false });
  expect(existsSync(join(pub, 'cmaps', 'UniJIS-UTF16-H.bcmap'))).toBe(true);
  expect(existsSync(join(pub, 'standard_fonts', 'FoxitSerif.pfb'))).toBe(true);
  expect(existsSync(join(pub, 'wasm', 'openjpeg.wasm'))).toBe(true);
  expect(existsSync(join(pub, 'wasm', 'jbig2.wasm'))).toBe(true);
  for (const dir of ['cmaps', 'standard_fonts', 'wasm']) {
    expect(readdirSync(join(pub, dir)).filter((f) => f.endsWith('.js')), dir).toEqual([]);
  }
});
