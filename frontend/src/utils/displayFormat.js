// The choice under Settings > Appearance > Lists; desktopClient keeps it up to date.
let chosen = {};

export function setDisplayFormats(settings) {
  chosen = settings || {};
}

const units = {
  decimal_si: ['B', 'KB', 'MB', 'GB', 'TB'],
  french: ['o', 'Ko', 'Mo', 'Go', 'To'],
  cyrillic: ['Б', 'КБ', 'МБ', 'ГБ', 'ТБ'],
  binary_iec: ['B', 'KiB', 'MiB', 'GiB', 'TiB'],
};

function unitFamily(mode) {
  if (Object.hasOwn(units, mode)) return mode;
  const language = globalThis.navigator?.language || '';
  if (/^fr/i.test(language)) return 'french';
  if (/^(ru|uk|be|bg|kk|ky|mn|sr(?!-Latn)|mk|tg)(-|$)/i.test(language)) return 'cyrillic';
  return 'decimal_si';
}

export function unitBase(mode = chosen.filesizeDisplayFormat) {
  return mode === 'binary_iec' ? 1024 : 1000;
}

export function formatSize(bytes, mode = chosen.filesizeDisplayFormat, { truncated = false } = {}) {
  if (bytes == null) return '-';
  const value = Number(bytes);
  if (Number.isNaN(value)) return '-';
  // "~" marks a lower-bound size when the recursive walk hits its safety cap.
  const prefix = truncated ? '~' : '';
  if (mode === 'bytes') return `${prefix}${value.toLocaleString()} bytes`;

  const family = unitFamily(mode);
  const base = unitBase(family);
  let index = 0;
  let digits = String(value);
  while (index < 4 && Number(digits) >= base) {
    index++;
    digits = (value / base ** index).toFixed(index < 3 ? 1 : 2);
  }
  if (family === 'french' || family === 'cyrillic') digits = digits.replace('.', ',');
  return `${prefix}${digits} ${units[family][index]}`;
}

export function formatRate(bytesPerSecond, mode = chosen.filesizeDisplayFormat) {
  const family = unitFamily(mode);
  return `${formatSize(Math.round(bytesPerSecond), family)}/${family === 'cyrillic' ? 'с' : 's'}`;
}

export function timeLeft(seconds) {
  if (!(seconds > 0 && Number.isFinite(seconds))) return null;
  const s = Math.ceil(seconds);
  if (s < 60) return `${s} s left`;
  const m = Math.floor(s / 60);
  if (m < 10) return `${m} min ${s % 60} s left`;
  return m < 60 ? `${m} min left` : `${Math.floor(m / 60)} h ${m % 60} min left`;
}

export function formatDateTime(value, mode = chosen.datetimeDisplayFormat, now = Date.now()) {
  if (!value) return '-';
  let raw;
  try {
    raw = Number(value);
  } catch {
    return '-';
  }
  if (!raw || !Number.isFinite(raw)) return '-';
  // Server returns Unix timestamps in seconds; JS Date() expects milliseconds.
  // Values < 1e10 (before 2001-09-09 in ms) are unambiguously seconds.
  const ms = raw < 1e10 ? raw * 1000 : raw;
  const date = new Date(ms);
  if (Number.isNaN(date.getTime())) return '-';

  if (mode === 'iso') {
    const year = String(date.getFullYear()).padStart(4, '0');
    const pad = (part) => String(part).padStart(2, '0');
    return `${year}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
  }
  if (mode === 'relative') {
    const minutes = Math.floor((now - ms) / 60_000);
    if (minutes < 1) return 'just now';
    if (minutes < 60) return `${minutes} min ago`;
    if (minutes < 1440) return `${Math.floor(minutes / 60)} h ago`;
    if (minutes < 43200) {
      const days = Math.floor(minutes / 1440);
      return days === 1 ? '1 day ago' : `${days} days ago`;
    }
  }
  return `${date.toLocaleDateString()} ${date.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })}`;
}

/** Why a list shows no rows. */
export function nothingShown(total, filter) {
  if (!total) return 'This folder is empty.';
  return filter.trim() ? 'Nothing here matches the filter.' : 'Only hidden files are here.';
}

/** The line above a file list: about as long with a selection as without. */
export function itemCount(place, total, selected) {
  if (selected) return `${selected} of ${total} selected`;
  return `${place}: ${total} item${total === 1 ? '' : 's'}`;
}
