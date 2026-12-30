// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { renderAsync } from 'docx-preview';
import { OfficeDocxViewer } from '../viewers/UniversalViewer.jsx';

vi.mock('docx-preview', () => ({ renderAsync: vi.fn() }));

const bytes = Uint8Array.of(0, 1, 2, 3).subarray(1, 3);

beforeEach(() => {
  renderAsync.mockReset();
});
afterEach(cleanup);

it('passes the file bytes, separate containers and page options to docx-preview', async () => {
  renderAsync.mockImplementation(async (_data, body, styles) => {
    body.textContent = 'A page';
    styles.append(document.createElement('style'));
  });
  const { container, unmount } = render(<OfficeDocxViewer bytes={bytes} />);
  expect(screen.getByText('Formatting document...')).toBeInTheDocument();
  await screen.findByText('A page');

  expect(renderAsync).toHaveBeenCalledTimes(1);
  const [data, body, styles, options] = renderAsync.mock.calls[0];
  expect(data).toBeInstanceOf(ArrayBuffer);
  expect(Array.from(new Uint8Array(data))).toEqual([1, 2]);
  expect(body).toBeInstanceOf(HTMLElement);
  expect(styles).toBeInstanceOf(HTMLElement);
  expect(body).not.toBe(styles);
  expect(container).toContainElement(body);
  expect(container).toContainElement(styles);
  expect(options).toEqual({
    className: 'docx',
    inWrapper: true,
    ignoreWidth: false,
    ignoreHeight: false,
    breakPages: true,
    renderHeaders: true,
    renderFooters: true,
    renderFootnotes: true,
    renderEndnotes: true,
    renderComments: false,
    renderAltChunks: false,
    useBase64URL: true,
    experimental: false,
  });
  unmount();
  expect(styles).not.toBeInTheDocument();
});

it('sanitizes the preview and prevents navigation from document links', async () => {
  renderAsync.mockImplementation(async (_data, body) => {
    body.innerHTML = '<p>Hello</p><script></script><iframe></iframe><object></object><embed><img src=x onerror="x()"><a href="https://e.x"><span>link</span></a>';
  });
  const { container } = render(<OfficeDocxViewer bytes={bytes} />);

  expect(await screen.findByText('Hello')).toBeVisible();
  expect(container.querySelector('script, iframe, object, embed, [onerror]')).toBeNull();
  expect(fireEvent.click(screen.getByText('link'))).toBe(false);
});

it('calls onFailed when rendering rejects', async () => {
  const onFailed = vi.fn();
  renderAsync.mockRejectedValueOnce(new Error('Invalid document'));
  render(<OfficeDocxViewer bytes={bytes} onFailed={onFailed} />);

  await waitFor(() => expect(onFailed).toHaveBeenCalledTimes(1));
});

it('shows the empty document message when rendering produces no text', async () => {
  renderAsync.mockImplementation(async (_data, body) => {
    body.innerHTML = '<section> </section>';
  });
  render(<OfficeDocxViewer bytes={bytes} />);

  expect(await screen.findByText('This document contains no text.')).toBeVisible();
});

it.each(['resolves', 'rejects'])('ignores a render that %s after unmount', async (outcome) => {
  const onFailed = vi.fn();
  let finish;
  renderAsync.mockImplementationOnce((_data, body) => new Promise((resolve, reject) => {
    finish = () => {
      body.innerHTML = '<script></script><p>Late content</p>';
      if (outcome === 'rejects') reject(new Error('Invalid document'));
      else resolve();
    };
  }));
  const { container, unmount } = render(<OfficeDocxViewer bytes={bytes} onFailed={onFailed} />);
  await waitFor(() => expect(renderAsync).toHaveBeenCalledTimes(1));
  const [, body, styles] = renderAsync.mock.calls[0];

  unmount();
  await act(async () => finish());
  expect(onFailed).not.toHaveBeenCalled();
  expect(container).toBeEmptyDOMElement();
  expect(body).not.toBeInTheDocument();
  expect(styles).not.toBeInTheDocument();
  expect(body.querySelector('script')).not.toBeNull();
});

it('keeps the new preview when a superseded render finishes late', async () => {
  let finishOldRender;
  renderAsync.mockImplementationOnce((_data, body, styles) => new Promise((resolve) => {
    finishOldRender = () => {
      body.textContent = 'Old page';
      styles.append(document.createElement('style'));
      resolve();
    };
  })).mockImplementationOnce(async (_data, body) => {
    body.textContent = 'New page';
  });
  const { rerender } = render(<OfficeDocxViewer bytes={bytes} />);
  await waitFor(() => expect(renderAsync).toHaveBeenCalledTimes(1));
  const [, oldBody, oldStyles] = renderAsync.mock.calls[0];

  rerender(<OfficeDocxViewer bytes={Uint8Array.of(4)} />);
  await screen.findByText('New page');
  await act(async () => finishOldRender());
  expect(screen.getByText('New page')).toBeVisible();
  expect(oldBody).not.toBeInTheDocument();
  expect(oldStyles).not.toBeInTheDocument();
});
