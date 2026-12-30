// @vitest-environment jsdom
import { createElement } from 'react';
import { cleanup, render, screen, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import LocalBrowser from '../components/LocalBrowser.jsx';
import { DialogProvider } from '../dialogs/DialogProvider.jsx';
import { writePerformancePrefs } from '../services/performancePrefs.js';
import { SettingField, visibleFields } from '../pages/settings/SettingField.jsx';
import { formatDateTime, formatRate, formatSize, nothingShown, setDisplayFormats } from '../utils/displayFormat.js';

const { getSettings, list } = vi.hoisted(() => ({ getSettings: vi.fn(), list: vi.fn() }));
vi.mock('../client/appClient.js', () => ({
  createAppClient: () => ({ settings: { get: getSettings }, local: { list }, native: {} }),
}));
vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }),
}));

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  window.localStorage.clear();
  delete document.documentElement.dataset.performanceMode;
});

it.each([
  [0, 'binary_iec', '0 B'],
  [1023, 'binary_iec', '1023 B'],
  [1024, 'binary_iec', '1.0 KiB'],
  [1536, 'binary_iec', '1.5 KiB'],
  [2 * 1024 ** 2, 'binary_iec', '2.0 MiB'],
  [1.25 * 1024 ** 3, 'binary_iec', '1.25 GiB'],
  [10 ** 9, 'binary_iec', '953.7 MiB'],
  [999, 'decimal_si', '999 B'],
  [1500, 'decimal_si', '1.5 KB'],
  [2 * 1000 ** 2, 'decimal_si', '2.0 MB'],
  [10 ** 9, 'decimal_si', '1.00 GB'],
  [1536, undefined, '1.5 KB'],
  [1536, 'unknown', '1.5 KB'],
  [999_949, 'decimal_si', '999.9 KB'],
  [999_950, 'decimal_si', '1.0 MB'],
  [1024 ** 2 - 1, 'binary_iec', '1.0 MiB'],
  [1024 ** 4, 'binary_iec', '1.00 TiB'],
  [10 ** 12 - 1, 'decimal_si', '1.00 TB'],
  [0, 'french', '0 o'],
  [1250, 'french', '1,3 Ko'],
  [10 ** 9, 'cyrillic', '1,00 ГБ'],
  [null, 'bytes', '-'],
  [NaN, 'binary_iec', '-'],
])('formats size %s in %s mode', (size, mode, expected) => {
  expect(formatSize(size, mode)).toBe(expected);
});

it.each([
  ['en-US', '6.7 MB/s'],
  ['fr-CA', '6,7 Mo/s'],
  ['sr-Latn-RS', '6.7 MB/s'],
  ...['ru-RU', 'uk', 'be', 'bg', 'kk', 'ky', 'mn', 'sr-Cyrl', 'mk', 'tg'].map((lang) => [lang, '6,7 МБ/с']),
])('uses the language %s for automatic units and byte-mode rates', (language, rate) => {
  vi.stubGlobal('navigator', { language });
  expect(formatRate(6_700_000)).toBe(rate);
  expect(formatRate(6_700_000, 'bytes')).toBe(rate);
  expect(formatSize(6_700_000, 'auto')).toBe(rate.split('/')[0]);
  expect(formatSize(6_700_000, 'unknown')).toBe(rate.split('/')[0]);
});

it('shows the exact localized byte count and preserves the truncated prefix', () => {
  const size = 1024 ** 2;
  expect(formatSize(size, 'bytes')).toBe(`${size.toLocaleString()} bytes`);
  expect(formatSize(size, 'bytes', { truncated: true })).toBe(`~${size.toLocaleString()} bytes`);
  expect(formatSize(1536, 'binary_iec', { truncated: true })).toBe('~1.5 KiB');
});

const localDate = new Date(2024, 0, 2, 3, 4, 5);
const timestamp = localDate.getTime();
const isoDate = '2024-01-02 03:04:05';

function localeDate(ms) {
  const date = new Date(ms);
  return `${date.toLocaleDateString()} ${date.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}`;
}

it('formats seconds and milliseconds as the same local ISO date', () => {
  expect(formatDateTime(timestamp / 1000, 'iso')).toBe(isoDate);
  expect(formatDateTime(timestamp, 'iso')).toBe(isoDate);
});

it('uses the existing locale format by default and for unknown modes', () => {
  for (const mode of ['locale', undefined, 'unknown']) {
    expect(formatDateTime(timestamp, mode)).toBe(localeDate(timestamp));
  }
});

it.each([null, '', 0, NaN, 'invalid', 9e15])('returns a placeholder for date %s', (value) => {
  expect(formatDateTime(value, 'iso')).toBe('-');
});

it.each([
  [59_000, 'just now'],
  [60_000, '1 min ago'],
  [3_599_000, '59 min ago'],
  [3_600_000, '1 h ago'],
  [86_399_000, '23 h ago'],
  [86_400_000, '1 day ago'],
  [30 * 86_400_000 - 1000, '29 days ago'],
  [30 * 86_400_000, localeDate(timestamp - 30 * 86_400_000)],
])('formats a timestamp %s ms ago', (age, expected) => {
  expect(formatDateTime(timestamp - age, 'relative', timestamp)).toBe(expected);
});

it('shows the choice in use while none is saved', () => {
  render(createElement(SettingField, { field: visibleFields.find((f) => f.key === 'datetimeDisplayFormat'), value: null, onChange: vi.fn() }));
  expect(screen.getByLabelText('Dates and times').value).toBe('locale');
  expect(formatDateTime(timestamp)).toBe(localeDate(timestamp));
});

it('uses the saved choice where none is given', () => {
  expect([formatSize(1536), formatRate(1536)]).toEqual(['1.5 KB', '1.5 KB/s']);
  setDisplayFormats({ filesizeDisplayFormat: 'decimal_si', datetimeDisplayFormat: 'iso' });
  expect([formatSize(1500), formatRate(1500), formatDateTime(timestamp)]).toEqual(['1.5 KB', '1.5 KB/s', isoDate]);
  setDisplayFormats({ filesizeDisplayFormat: 'bytes' });
  expect([formatSize(1536), formatRate(1536)]).toEqual([`${(1536).toLocaleString()} bytes`, '1.5 KB/s']);
  setDisplayFormats(null);
});

it('updates the local Size and Modified cells when desktop settings are saved', async () => {
  // jsdom has no layout. Give the virtual list a viewport so it renders the file.
  vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockReturnValue(600);
  vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockReturnValue(600);
  const entry = { name: 'notes.txt', type: 'file', path: 'C:/data/notes.txt', size: 1536, mtime: timestamp };
  list.mockResolvedValue({ list: [entry], realPath: 'C:/data' });
  getSettings.mockResolvedValue({ filesizeDisplayFormat: 'binary_iec', datetimeDisplayFormat: 'locale' });

  render(createElement(DialogProvider, null, createElement(LocalBrowser)));
  const row = within((await screen.findByTitle(entry.name)).closest('.fs-file-row'));
  expect(row.getByText('1.5 KiB')).toBeTruthy();
  expect(row.getByText(localeDate(timestamp))).toBeTruthy();

  getSettings.mockResolvedValue({ filesizeDisplayFormat: 'bytes', datetimeDisplayFormat: 'iso' });
  writePerformancePrefs();
  expect(await row.findByText(`${entry.size.toLocaleString()} bytes`)).toBeTruthy();
  expect(row.getByText(isoDate)).toBeTruthy();
});

it('says why a list shows no rows', () => {
  expect(nothingShown(0, 'x')).toBe('This folder is empty.');
  expect(nothingShown(3, ' x')).toBe('Nothing here matches the filter.');
  expect(nothingShown(3, ' ')).toBe('Only hidden files are here.');
});
