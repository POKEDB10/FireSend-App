// @vitest-environment jsdom
import { afterEach, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import HexViewer from '../viewers/HexViewer.jsx';

afterEach(cleanup);

const rows = (container) => [...container.querySelectorAll('.fs-viewer-hex__row')];

it('each row shows the offset, the hex bytes and the printable text', () => {
  const bytes = new Uint8Array([72, 105, 10, 0, 255, 126]);
  const { container } = render(<HexViewer bytes={bytes} offset={32} />);
  const [row] = rows(container);
  const [offset, hex, text] = row.children;
  expect(offset.textContent).toBe('00000020');
  expect(hex.textContent.trimEnd()).toBe('48 69 0a 00 ff 7e');
  expect(text.textContent).toBe('Hi...~');
  expect(screen.queryByRole('button', { name: 'Next' })).toBeNull();
});

it('more than 8 KB is split into pages; Previous and Next move between them and stop at the ends', () => {
  const bytes = new Uint8Array(512 * 16 * 2 + 16).fill(65);
  const { container } = render(<HexViewer bytes={bytes} />);
  expect(screen.getByText('Page 1 of 3 (16,400 bytes)')).toBeTruthy();
  expect(screen.getByRole('button', { name: 'Previous' }).disabled).toBe(true);
  expect(rows(container)).toHaveLength(512);
  fireEvent.click(screen.getByRole('button', { name: 'Next' }));
  expect(screen.getByText('Page 2 of 3 (16,400 bytes)')).toBeTruthy();
  expect(rows(container)[0].children[0].textContent).toBe('00002000');
  fireEvent.click(screen.getByRole('button', { name: 'Next' }));
  expect(rows(container)).toHaveLength(1);
  expect(screen.getByRole('button', { name: 'Next' }).disabled).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Previous' }));
  expect(screen.getByText('Page 2 of 3 (16,400 bytes)')).toBeTruthy();
});

it('a plain array of byte values works the same as a Uint8Array', () => {
  const { container } = render(<HexViewer bytes={[0x41, 0x42]} />);
  expect(rows(container)[0].children[1].textContent.trimEnd()).toBe('41 42');
});
