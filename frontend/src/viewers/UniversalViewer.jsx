import { getPref } from '../services/prefs.js';
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { convertFileSrc } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import Editor from '../components/Editor.jsx';
import { useDialogs } from '../dialogs/DialogProvider.jsx';
import AppIcon from '../components/AppIcon.jsx';
import FileTypeIcon from '../components/FileTypeIcon.jsx';
import IconButtonWithTooltip from '../components/IconButtonWithTooltip.jsx';
import { createAppClient } from '../client/appClient.js';
import ImageViewer from './ImageViewer.jsx';
import VideoViewer from './VideoViewer.jsx';
import AudioViewer from './AudioViewer.jsx';
import HexViewer from './HexViewer.jsx';
import PdfViewer from './PdfViewer.jsx';
import MetadataInspector from './MetadataInspector.jsx';
import { activityLogger } from '../services/activityLogger.js';
import { askBeforeReplacing, leftOutText } from '../utils/archiveReplace.js';
import { Button } from '../components/ui/Button.jsx';
import { ModalOverlay, ModalPanel } from '../components/ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';
import { formatSize } from '../utils/displayFormat.js';

const REMOTE_CHANGED_PREFIX = 'REMOTE_CHANGED: ';
const LARGE_WARNING_BYTES = 100 * 1024 * 1024;
const PARTIAL_PREVIEW_BYTES = 2 * 1024 * 1024;
const RANGE_CHUNK_BYTES = 4 * 1024 * 1024;
const BINARY_CHUNK_BYTES = 16 * 1024 * 1024;
const MAX_BINARY_RANGE_BYTES = 2 * BINARY_CHUNK_BYTES;
const HEX_PREVIEW_BYTES = 128 * 1024;
const OFFICE_EXTENSIONS = new Set(['docx', 'doc', 'xlsx', 'xls', 'pptx', 'ppt', 'odt', 'ods', 'odp']);

const TEXT_EXTENSIONS = new Set([
  'txt', 'log', 'ini', 'conf', 'cfg', 'env', 'json', 'xml', 'yaml', 'yml', 'toml', 'js', 'jsx', 'ts', 'tsx',
  'css', 'scss', 'sass', 'less', 'html', 'htm', 'md', 'markdown', 'rs', 'py', 'go', 'java', 'c', 'h',
  'cpp', 'cc', 'cxx', 'hpp', 'php', 'rb', 'swift', 'sql', 'sh', 'bash', 'zsh', 'ps1', 'bat', 'cmd',
]);

function fileExtension(path = '') {
  const lower = String(path || '').toLowerCase();
  const dot = lower.lastIndexOf('.');
  return dot >= 0 ? lower.slice(dot + 1) : '';
}

function parentPath(path = '', source = 'remote') {
  const normalized = String(path || '').replace(/\\/g, '/');
  const parts = normalized.split('/').filter(Boolean);
  parts.pop();
  if (source === 'remote') return parts.length ? `/${parts.join('/')}` : '/';
  if (/^[A-Za-z]:/.test(normalized)) {
    const drive = normalized.slice(0, 2);
    return parts.length > 1 ? `${drive}\\${parts.slice(1).join('\\')}` : `${drive}\\`;
  }
  if (String(path).startsWith('/')) return `/${parts.join('/')}`;
  return parts.length ? parts.join('/') : '.';
}

function viewerKindFromPath(path = '', meta = {}) {
  if (meta.viewerKind) return meta.viewerKind;
  const ext = fileExtension(path);
  if (ext === 'md' || ext === 'markdown') return 'markdown';
  if (ext === 'html' || ext === 'htm') return 'html';
  if (ext === 'pdf') return 'pdf';
  if (['png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'svg', 'ico', 'avif'].includes(ext)) return 'image';
  if (['mp4', 'webm', 'mov', 'mkv', 'avi', 'm4v', 'flv'].includes(ext)) return 'video';
  if (['mp3', 'wav', 'ogg', 'flac', 'm4a', 'aac', 'wma'].includes(ext)) return 'audio';
  if (['docx', 'doc'].includes(ext)) return 'docx';
  if (['xlsx', 'xls', 'csv'].includes(ext)) return 'spreadsheet';
  if (['pptx', 'ppt'].includes(ext)) return 'pptx';
  if (['odt', 'ods', 'odp'].includes(ext)) return 'office-open';
  if (['zip', 'jar', 'tar', 'tgz', 'tbz2', 'txz', 'gz', 'bz2', 'xz', '7z', 'rar'].includes(ext)) return 'archive';
  return TEXT_EXTENSIONS.has(ext) ? 'text' : 'hex';
}

function languageForPath(path = '') {
  const ext = fileExtension(path);
  if (['js', 'jsx', 'mjs', 'cjs'].includes(ext)) return 'javascript';
  if (['ts', 'tsx'].includes(ext)) return 'typescript';
  if (ext === 'json') return 'json';
  if (['html', 'htm'].includes(ext)) return 'html';
  if (['css', 'scss', 'sass', 'less'].includes(ext)) return 'css';
  if (['md', 'markdown'].includes(ext)) return 'markdown';
  if (['yaml', 'yml'].includes(ext)) return 'yaml';
  if (ext === 'toml') return 'toml';
  if (ext === 'py') return 'python';
  if (ext === 'rs') return 'rust';
  if (['c', 'h', 'cpp', 'cc', 'cxx', 'hpp'].includes(ext)) return 'cpp';
  if (ext === 'java') return 'java';
  if (ext === 'php') return 'php';
  if (ext === 'sql') return 'sql';
  if (['sh', 'bash', 'zsh', 'ps1', 'bat', 'cmd'].includes(ext)) return 'shell';
  if (['ini', 'conf', 'cfg', 'env', 'properties'].includes(ext)) return 'properties';
  return 'text';
}

function bytesToText(bytes) {
  if (!bytes) return '';
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  return new TextDecoder('utf-8', { fatal: false }).decode(u8);
}

// The editor can save a file back unchanged only when it is valid UTF-8 without NUL bytes (UTF-16 has them).
// ignoreBOM keeps a UTF-8 BOM in the text, so it is written back.
function decodeEditableText(bytes) {
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes || []);
  try {
    const text = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true }).decode(u8);
    return { text, exact: !text.includes('\u0000') };
  } catch {
    return { text: new TextDecoder('utf-8', { ignoreBOM: true }).decode(u8), exact: false };
  }
}

function bytesToArrayBuffer(bytes) {
  if (!bytes) return new ArrayBuffer(0);
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  return u8.buffer.slice(u8.byteOffset, u8.byteOffset + u8.byteLength);
}

function bytesToBlobUrl(bytes, mime) {
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes || []);
  const blob = new Blob([u8], { type: mime || 'application/octet-stream' });
  return URL.createObjectURL(blob);
}

function mimeTypeForPath(path = '') {
  const ext = fileExtension(path);
  switch (ext) {
    case 'png': return 'image/png';
    case 'jpg':
    case 'jpeg': return 'image/jpeg';
    case 'gif': return 'image/gif';
    case 'webp': return 'image/webp';
    case 'bmp': return 'image/bmp';
    case 'svg': return 'image/svg+xml';
    case 'ico': return 'image/x-icon';
    case 'avif': return 'image/avif';
    case 'mp3': return 'audio/mpeg';
    case 'wav': return 'audio/wav';
    case 'ogg': return 'audio/ogg';
    case 'flac': return 'audio/flac';
    case 'm4a': return 'audio/mp4';
    case 'aac': return 'audio/aac';
    case 'mp4': return 'video/mp4';
    case 'webm': return 'video/webm';
    case 'pdf': return 'application/pdf';
    default: return 'application/octet-stream';
  }
}

/** Changes only the space between the parts: going through JSON.stringify would round long numbers and drop double keys. */
function respaceJson(raw, pretty) {
  try {
    JSON.parse(raw);
  } catch {
    return raw || '';
  }
  const parts = raw.match(/"(?:[^"\\]|\\.)*"|[{}[\],:]|[^\s{}[\],:"]+/g);
  const out = [];
  let depth = 0;
  // Not further in than 40 levels: a small file with thousands would grow beyond the memory.
  const newLine = () => { if (pretty) out.push(`\n${'  '.repeat(Math.min(depth, 40))}`); };
  parts.forEach((part, n) => {
    if (part === '}' || part === ']') {
      depth -= 1;
      if (!/^[{[]$/.test(parts[n - 1])) newLine();
    }
    out.push(part === ':' && pretty ? ': ' : part);
    if (part === '{' || part === '[') {
      depth += 1;
      if (!/^[}\]]$/.test(parts[n + 1])) newLine();
    } else if (part === ',') {
      newLine();
    }
  });
  return out.join('');
}

async function readBinaryBytes(viewer, source, path, target, start = 0, isStale = null, profileId = null) {
  let result = target > 0 ? new Uint8Array(target) : null;
  let written = 0;
  while (!result || written < result.length) {
    // The user left this file: stop reading instead of pulling the rest over the network for nothing.
    if (isStale?.()) break;
    const length = Math.min(BINARY_CHUNK_BYTES, result ? result.length - written : BINARY_CHUNK_BYTES);
    const { bytes, totalSize } = await viewer.readRangeBin({ source, path, offset: start + written, length, profileId });
    if (!bytes.length) break;
    result ??= new Uint8Array(totalSize);
    const chunk = bytes.subarray(0, result.length - written);
    result.set(chunk, written);
    written += chunk.length;
  }
  return result?.subarray(0, written) ?? new Uint8Array(0);
}

export async function readBytes(client, source, path, totalSize, limit = null, isStale = null, profileId = null) {
  const target = typeof limit === 'number' ? Math.min(limit, totalSize || limit) : (totalSize || 0);
  if (client.viewer.readRangeBin) {
    if (limit === 0) return new Uint8Array(0);
    return readBinaryBytes(client.viewer, source, path, target, 0, isStale, profileId);
  }

  // Fast single-pass read for files within single chunk limit (up to 4MB) or if totalSize is small
  if (target > 0 && target <= RANGE_CHUNK_BYTES) {
    const payload = await client.viewer.readRange({ source, path, offset: 0, length: target, profileId });
    const raw = payload?.bytes;
    if (!raw || raw.length === 0) return new Uint8Array(0);
    return raw instanceof Uint8Array ? raw : new Uint8Array(raw);
  }

  const chunkList = [];
  let offset = 0;
  let total = 0;

  while (offset < target || (!totalSize && offset === 0)) {
    const length = Math.min(RANGE_CHUNK_BYTES, Math.max(1, (target ? target - offset : RANGE_CHUNK_BYTES)));
    const payload = await client.viewer.readRange({ source, path, offset, length, profileId });
    const raw = payload?.bytes;
    if (!raw || raw.length === 0) break;

    const chunk = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
    chunkList.push(chunk);
    total += chunk.length;
    offset += chunk.length;

    if (payload.eof || (limit && total >= limit)) break;
  }

  const finalSize = typeof limit === 'number' ? Math.min(total, limit) : total;
  const result = new Uint8Array(finalSize);
  let curOffset = 0;
  for (let i = 0; i < chunkList.length; i += 1) {
    const chunk = chunkList[i];
    if (curOffset >= finalSize) break;
    const toCopy = Math.min(chunk.length, finalSize - curOffset);
    result.set(chunk.subarray(0, toCopy), curOffset);
    curOffset += toCopy;
  }
  return result;
}

function Toolbar({
  fullPath,
  kind,
  readOnly,
  meta,
  dirty,
  saving,
  inspectorOpen,
  isCode = false,
  formatMode = 'formatted',
  onToggleFormatMode,
  onToggleInspector,
  onSave,
  onReload,
  externalBusy,
  externalActive,
  onEditExternal,
  onOpenWith,
}) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return undefined;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);
  const split = Math.max(fullPath.lastIndexOf('/'), fullPath.lastIndexOf('\\'));
  const state = saving ? 'Saving' : dirty ? 'Not saved' : '';
  const kindLabel = { html: 'HTML', pdf: 'PDF', docx: 'Document', pptx: 'Presentation', 'office-open': 'Document' }[kind]
    || kind.charAt(0).toUpperCase() + kind.slice(1);
  const saveLabel = saving ? 'Saving...' : 'Save (Ctrl+S)';

  const handleCopyPath = () => {
    if (!fullPath) return;
    navigator.clipboard?.writeText?.(fullPath).then(() => {
      setCopied(true);
    }).catch(() => {});
  };

  return (
    <div className="fs-viewer-toolbar">
      <div className="fs-viewer-toolbar__title">
        {fullPath && (
          <Button className="fs-viewer-path" onClick={handleCopyPath} title={`Copy path: ${fullPath}`}>
            {split > 0 && <span className="fs-viewer-directory">{fullPath.slice(0, split)}</span>}
            <span className="fs-viewer-filename">{fullPath.slice(Math.max(0, split))}</span>
          </Button>
        )}
        {copied && <span className="fs-viewer-muted" role="status">Path copied!</span>}
        <div className="fs-viewer-toolbar__meta">
          {meta?.size != null && <span>{formatSize(meta.size)}</span>}
          {state && <span>{state}</span>}
          {readOnly && <span>Read only</span>}
          <span>{kindLabel}</span>
        </div>
      </div>
      <div className="fs-viewer-toolbar__actions">
        {isCode && (
          <div className="fs-viewer-format-toggle">
            <Button onClick={() => onToggleFormatMode?.('formatted')} title="Formatted view" aria-pressed={formatMode === 'formatted'}>
              Formatted
            </Button>
            <Button onClick={() => onToggleFormatMode?.('raw')} title="Raw unformatted view" aria-pressed={formatMode === 'raw'}>
              Raw
            </Button>
          </div>
        )}
        <IconButtonWithTooltip label={inspectorOpen ? 'Hide file details' : 'File details'} onClick={onToggleInspector} active={inspectorOpen} ariaPressed={inspectorOpen}>
          <AppIcon name="info" />
        </IconButtonWithTooltip>
        <IconButtonWithTooltip label="Reload (Ctrl+R)" onClick={onReload}>
          <AppIcon name="refresh" />
        </IconButtonWithTooltip>
        <Button variant="viewer" tone={dirty && !saving ? 'primary' : undefined} aria-label={saveLabel} title={saveLabel} onClick={onSave} disabled={!dirty || saving}>
          Save
        </Button>
        <Button variant="viewer" onClick={onEditExternal} disabled={externalBusy || externalActive}>Edit in another app</Button>
        <Button variant="viewer" onClick={onOpenWith} disabled={externalBusy}>Open with...</Button>
      </div>
    </div>
  );
}

function LargeFileGate({ meta, local, onPartial, onFull }) {
  return (
    <div className="fs-viewer-state">
      <h2>Large file</h2>
      <div>
        {formatSize(meta?.size || LARGE_WARNING_BYTES)} may take a while to load.
        {onPartial ? ' You can look at the first part only, or load the whole file.' : ''}
      </div>
      <div className="fs-viewer-state__actions">
        {onPartial && <Button variant="chrome" onClick={onPartial}>Show the first part</Button>}
        <Button variant="viewer" tone="primary" onClick={onFull}>{local ? 'Open whole file' : 'Download fully'}</Button>
      </div>
    </div>
  );
}

function TextEditorPane({
  editorRef,
  zoomPercent,
  onZoom,
  lineWrapping,
  content,
  setContent,
  language,
  readOnly = false,
  lineEnding,
  splitPreview = null,
}) {
  return (
    <div className={`fs-viewer-editor${splitPreview ? ' fs-viewer-editor--split' : ''}`}>
      <div className="fs-viewer-editor__code">
        <Editor
          ref={editorRef}
          value={content}
          onChange={setContent}
          language={language}
          readOnly={readOnly}
          lineWrapping={lineWrapping}
          zoomPercent={zoomPercent}
          onCtrlWheelZoom={(event) => { onZoom(event.deltaY < 0 ? 10 : -10); return true; }}
          lineEnding={lineEnding}
        />
      </div>
      {splitPreview ? <div className="fs-viewer-editor__preview">{splitPreview}</div> : null}
    </div>
  );
}

function previewStyle() {
  const root = getComputedStyle(document.documentElement);
  const token = (name) => root.getPropertyValue(name).trim();
  return `<style>
    body { background: ${token('--fs-bg')}; color: ${token('--fs-text')}; font: 16px/1.6 ${token('--fs-font-sans')};
      max-width: 760px; margin: auto; padding: 24px; overflow-wrap: anywhere; }
    body > :first-child { margin-top: 0; }
    a { color: ${token('--fs-accent-secondary')}; }
    pre { background: ${token('--fs-surface-2')}; padding: 12px; overflow: auto; }
    code, pre { font-family: ${token('--fs-font-mono')}; }
    img { max-width: 100%; }
    h1, h2, h3, h4, h5, h6, strong, b { font-weight: 600; }
  </style>`;
}

function MarkdownPreview({ content }) {
  const [style, setStyle] = useState(previewStyle);
  useEffect(() => {
    const observer = new MutationObserver(() => setStyle(previewStyle()));
    observer.observe(document.documentElement, { attributeFilter: ['data-theme-id'] });
    return () => observer.disconnect();
  }, []);
  const [html, setHtml] = useState('');
  useEffect(() => {
    let alive = true;
    Promise.all([import('marked'), import('dompurify')])
      .then(([markedModule, dompurifyModule]) => {
        const raw = markedModule.marked.parse(content || '');
        const safe = dompurifyModule.default.sanitize(raw);
        if (alive) setHtml(safe);
      })
      .catch(() => {
        if (alive) setHtml('<p>Markdown preview failed.</p>');
      });
    return () => {
      alive = false;
    };
  }, [content]);
  return <iframe title="Markdown preview" className="fs-viewer-frame" sandbox="" srcDoc={style + html} />;
}

function HtmlViewer({ onOpenBrowser, ...editor }) {
  const [mode, setMode] = useState('raw');
  return (
    <div className="fs-viewer-html">
      <div className="fs-viewer-segment">
        {['raw', 'rendered'].map((item) => (
          <button key={item} type="button" className={mode === item ? 'active' : ''} onClick={() => setMode(item)}>
            {item === 'raw' ? 'Raw' : 'Rendered'}
          </button>
        ))}
        <Button onClick={onOpenBrowser}>Open in browser</Button>
      </div>
      {mode === 'raw' ? (
        <TextEditorPane {...editor} language="html" />
      ) : (
        <iframe title="HTML Preview" className="fs-viewer-frame" sandbox="allow-same-origin" srcDoc={editor.content} />
      )}
    </div>
  );
}

export function OfficeDocxViewer({ bytes, onFailed }) {
  const bodyRef = useRef(null);
  const styleRef = useRef(null);
  const [empty, setEmpty] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');

  useEffect(() => {
    let alive = true;
    const bodyHost = bodyRef.current;
    const styleHost = styleRef.current;
    bodyHost.replaceChildren();
    styleHost.replaceChildren();
    setLoading(true);
    setError('');

    Promise.all([import('docx-preview'), import('dompurify')])
      .then(async ([{ renderAsync }, { default: DOMPurify }]) => {
        if (!alive) return;
        // Keep each render detached until its body is sanitized and still current.
        const bodyContainer = document.createElement('div');
        const styleContainer = document.createElement('div');
        await renderAsync(bytesToArrayBuffer(bytes), bodyContainer, styleContainer, {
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
        if (!alive) return;

        DOMPurify.sanitize(bodyContainer, { IN_PLACE: true });
        styleHost.replaceChildren(styleContainer);
        bodyHost.replaceChildren(bodyContainer);
        setEmpty(!bodyContainer.textContent.trim());
        setLoading(false);
      })
      .catch((err) => {
        if (alive) {
          setError(String(err?.message || err));
          setLoading(false);
          onFailed?.();
        }
      });
    return () => { alive = false; };
  }, [bytes, onFailed]);

  return (
    <div className="fs-docx-viewport fs-viewer-document">
      <div ref={styleRef} />
      {!loading && !error && empty && <div className="fs-viewer-state"><h2>This document contains no text.</h2></div>}
      <div ref={bodyRef} onClick={(event) => {
        if (event.target.closest?.('a')) event.preventDefault();
      }} />
      {loading && (
        <div className="fs-viewer-state"><h2>Formatting document...</h2></div>
      )}
      {!loading && error && (
        <div className="fs-viewer-state" role="alert">
          <h2>This file could not be opened</h2>
          <div>{error}</div>
        </div>
      )}
    </div>
  );
}

// A 1,000,000-row CSV parsed whole cost about 270 MB of heap; parse the header and 10,000 rows, show 1,000.
const CSV_PARSE_ROWS = 10001;
const TABLE_SHOWN_ROWS = 1000;

function parseCsv(text = '', maxRows = Infinity) {
  const rows = [];
  let row = [];
  let cell = '';
  let inQuotes = false;
  for (let i = 0; i < text.length && rows.length < maxRows; i++) {
    const char = text[i];
    const nextChar = text[i + 1];
    if (inQuotes) {
      if (char === '"' && nextChar === '"') {
        cell += '"';
        i++;
      } else if (char === '"') {
        inQuotes = false;
      } else {
        cell += char;
      }
    } else if (char === '"') {
      inQuotes = true;
    } else if (char === ',') {
      row.push(cell.trim());
      cell = '';
    } else if (char === '\r' && nextChar === '\n') {
      row.push(cell.trim());
      rows.push(row);
      row = [];
      cell = '';
      i++;
    } else if (char === '\n' || char === '\r') {
      row.push(cell.trim());
      rows.push(row);
      row = [];
      cell = '';
    } else {
      cell += char;
    }
  }
  if (rows.length < maxRows && (cell || row.length)) {
    row.push(cell.trim());
    rows.push(row);
  }
  return rows;
}

function SpreadsheetViewer({ bytes, path, textContent, onFailed }) {
  const [table, setTable] = useState({ headers: [], rows: [], more: false });
  const [sort, setSort] = useState(null);
  useEffect(() => {
    let alive = true;
    const ext = fileExtension(path);
    if (ext === 'csv') {
      try {
        const rawText = textContent || bytesToText(bytes);
        const parsed = parseCsv(rawText, CSV_PARSE_ROWS + 1);
        const rows = parsed.slice(0, CSV_PARSE_ROWS);
        const headers = (rows[0] || []).map((cell, index) => String(cell || `Column ${index + 1}`));
        const body = rows.slice(1).map((row) => headers.map((_, index) => row[index] ?? ''));
        if (alive) setTable({ headers, rows: body, more: parsed.length > CSV_PARSE_ROWS });
      } catch {
        if (alive) setTable({ headers: ['Preview'], rows: [['Spreadsheet preview failed.']] });
      }
    } else {
      import('read-excel-file/browser')
        .then(async (mod) => {
          const readFn = mod.readSheet || mod.default || mod;
          const uint8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes || []);
          const blob = new Blob([uint8]);
          const parsed = await readFn(blob, 1);
          const rawRows = (Array.isArray(parsed) && parsed[0] && typeof parsed[0] === 'object' && !Array.isArray(parsed[0]) && Array.isArray(parsed[0].data))
            ? parsed[0].data
            : (Array.isArray(parsed) ? parsed : []);
          const rows = Array.isArray(rawRows) ? rawRows : [];
          const headers = (rows[0] || []).map((cell, index) => String(cell ?? `Column ${index + 1}`));
          const body = rows.slice(1).map((row) => headers.map((_, index) => (row[index] != null ? String(row[index]) : '')));
          if (alive) setTable({ headers, rows: body });
        })
        .catch(() => {
          if (alive) onFailed?.();
        });
    }
    return () => {
      alive = false;
    };
  }, [bytes, path, textContent, onFailed]);
  const rows = useMemo(() => {
    if (!sort) return table.rows;
    return [...table.rows].sort((left, right) => String(left[sort.index] ?? '').localeCompare(String(right[sort.index] ?? '')));
  }, [sort, table.rows]);
  const count = (n) => n.toLocaleString('en-US');
  return (
    <div className="fs-viewer-table">
      {(rows.length > TABLE_SHOWN_ROWS || table.more) && (
        <div className="fs-viewer-muted" role="status">
          {table.more
            ? `Showing the first ${count(TABLE_SHOWN_ROWS)} of more than ${count(CSV_PARSE_ROWS - 1)} rows. Sorting covers the first ${count(CSV_PARSE_ROWS - 1)}.`
            : `Showing the first ${count(TABLE_SHOWN_ROWS)} of ${count(rows.length)} rows.`}
        </div>
      )}
      <table>
        <thead>
          <tr>
            {table.headers.map((header, index) => (
              <th key={`${header}-${index}`}>
                <button type="button" onClick={() => setSort({ index })}>{header}</button>
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.slice(0, TABLE_SHOWN_ROWS).map((row, rowIndex) => (
            <tr key={rowIndex}>
              {table.headers.map((_, cellIndex) => <td key={cellIndex}>{String(row[cellIndex] ?? '')}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function PptxTextViewer({ bytes, onFailed }) {
  const [slides, setSlides] = useState([]);
  useEffect(() => {
    let alive = true;
    import('jszip')
      .then(async (module) => {
        const zip = await module.default.loadAsync(bytesToArrayBuffer(bytes));
        const slideFiles = Object.keys(zip.files)
          .filter((name) => /^ppt\/slides\/slide\d+\.xml$/i.test(name))
          .sort((a, b) => a.localeCompare(b, undefined, { numeric: true }));
        const parsed = [];
        for (const name of slideFiles) {
          const xml = await zip.files[name].async('string');
          const text = [...xml.matchAll(/<a:t>(.*?)<\/a:t>/g)].map((match) => match[1]).join('\n').trim();
          parsed.push({ name, text: text || 'No text on this slide.' });
        }
        if (alive) setSlides(parsed);
      })
      .catch(() => {
        if (alive) onFailed?.();
      });
    return () => {
      alive = false;
    };
  }, [bytes, onFailed]);
  return (
    <div className="fs-viewer-outline">
      <div className="fs-viewer-muted">Text preview only</div>
      {slides.map((slide, index) => (
        <section key={slide.name}>
          <h3>Slide {index + 1}</h3>
          <pre>{slide.text}</pre>
        </section>
      ))}
    </div>
  );
}

function OpenDocumentViewer({ bytes, onFailed }) {
  const [text, setText] = useState('Loading document text...');
  useEffect(() => {
    let alive = true;
    import('jszip')
      .then(async (module) => {
        const zip = await module.default.loadAsync(bytesToArrayBuffer(bytes));
        const content = zip.files['content.xml'] ? await zip.files['content.xml'].async('string') : '';
        if (alive) setText(textFromXml(content) || 'No document text found.');
      })
      .catch(() => {
        if (alive) onFailed?.();
      });
    return () => {
      alive = false;
    };
  }, [bytes, onFailed]);
  return <pre className="fs-viewer-plain">{text}</pre>;
}

function textFromXml(xml = '') {
  return String(xml || '')
    .replace(/<[^>]+>/g, '\n')
    .replace(/&amp;/g, '&')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

function ArchiveInlineViewer({ client, file, source, path, server }) {
  const dialogs = useDialogs();
  const [state, setState] = useState({ loading: true, error: '', payload: null, folder: '', preview: null });
  // The extraction of the archive shown now: null, or { busy, text, failed }.
  const [extraction, setExtraction] = useState(null);
  const shownRef = useRef(null);
  useEffect(() => {
    const shown = {};
    shownRef.current = shown;
    setExtraction(null);
    return () => { shownRef.current = null; };
  }, [path, source]);
  useEffect(() => {
    let alive = true;
    setState({ loading: true, error: '', payload: null, folder: '', preview: null });
    client.archive.open(source, path, server)
      .then((payload) => {
        if (alive) setState({ loading: false, error: payload.unsupported ? payload.message : '', payload, folder: '', preview: null });
      })
      .catch((error) => {
        if (alive) setState({ loading: false, error: String(error?.message || error), payload: null, folder: '', preview: null });
      });
    return () => {
      alive = false;
    };
  }, [client.archive, path, server, source]);

  const entries = useMemo(() => {
    const folder = state.folder || '';
    return (state.payload?.entries || [])
      .filter((entry) => (entry.parent || '') === folder)
      .sort((left, right) => (left.entryType === right.entryType ? left.name.localeCompare(right.name) : left.entryType === 'dir' ? -1 : 1));
  }, [state.folder, state.payload?.entries]);

  const extractAll = useCallback(async () => {
    const shown = shownRef.current;
    const say = (next) => { if (shown && shownRef.current === shown) setExtraction(next); };
    say({ busy: true, text: 'Extracting...' });
    try {
      const done = await askBeforeReplacing(dialogs, (overwrite) => client.archive.extract({
        source,
        path,
        profileId: server,
        entries: [],
        destinationSource: source,
        destination: parentPath(path, source),
        overwrite,
      }));
      const leftOut = done?.skipped?.length ? `, left out ${done.skipped.length}` : '';
      say({ text: done ? `Extracted ${done.extracted} file(s)${leftOut}` : 'Nothing was changed.', title: leftOutText(done?.skipped) });
    } catch (error) {
      say({ text: String(error?.message || error), failed: true });
    }
  }, [client.archive, dialogs, path, server, source]);

  const wantedEntryRef = useRef(null);
  const previewEntry = useCallback(async (entry) => {
    // The second click of a double-click.
    if (wantedEntryRef.current === entry) return;
    wantedEntryRef.current = entry;
    const show = (preview) => {
      if (wantedEntryRef.current !== entry) return;
      wantedEntryRef.current = null;
      setState((current) => ({ ...current, preview }));
    };
    if (entry.entryType === 'dir') {
      wantedEntryRef.current = null;
      setState((current) => ({ ...current, folder: entry.path, preview: null }));
      return;
    }
    try {
      const payload = await client.archive.readEntry({ source, path, profileId: server, entryPath: entry.path, maxBytes: 512 * 1024 });
      const text = bytesToText(payload.bytes);
      show({ entry, text, bytes: payload.bytes, truncated: payload.truncated });
    } catch (error) {
      show({ entry, text: String(error?.message || error), bytes: [], truncated: false });
    }
  }, [client.archive, path, server, source]);

  if (state.loading) return <div className="fs-viewer-state"><h2>Reading archive...</h2></div>;
  if (state.error) return <div className="fs-viewer-state" role="alert"><h2>This file could not be opened</h2><div>{state.error}</div></div>;

  return (
    <div className="fs-viewer-archive">
      <div className="fs-viewer-archive__bar">
        <span>{file.name}</span>
        {extraction && (
          <span role={extraction.failed ? 'alert' : 'status'} className={extraction.failed ? 'fs-danger' : 'fs-viewer-muted'} title={extraction.title || undefined}>
            {extraction.text}
          </span>
        )}
        <Button variant="chrome" onClick={extractAll} disabled={Boolean(extraction?.busy)}>Extract all</Button>
      </div>
      <div className="fs-viewer-archive__body">
        <div className="fs-viewer-archive__list">
          {state.folder ? (
            <Button
              onClick={() => {
                wantedEntryRef.current = null;
                setState((current) => ({ ...current, folder: parentPath(current.folder, 'remote').replace(/^\//, ''), preview: null }));
              }}
            >
              ..
            </Button>
          ) : null}
          {entries.map((entry) => (
            <button type="button" key={`${entry.entryType}:${entry.path}`} onClick={() => previewEntry(entry)}>
              <FileTypeIcon entryType={entry.entryType} name={entry.name} size={16} />
              <span>{entry.name}</span>
              <small>{entry.entryType === 'file' ? formatSize(entry.size) : ''}</small>
            </button>
          ))}
        </div>
        <div className="fs-viewer-archive__preview">
          {state.preview ? (
            <>
              <div className="fs-viewer-muted">{state.preview.entry.path}{state.preview.truncated ? ' - partial preview' : ''}</div>
              <pre>{state.preview.text}</pre>
            </>
          ) : (
            <div className="fs-viewer-muted">Select an archive file to preview it here.</div>
          )}
        </div>
      </div>
    </div>
  );
}

function externalEditMessage(edit) {
  switch (edit.state) {
    case 'uploaded':
      return `Editing in another app. Last upload: ${new Date(Number(edit.at)).toLocaleTimeString()}`;
    case 'conflict':
      return `The file changed on the server, so your saves are no longer uploaded. Your copy is at ${edit.localPath}.`;
    case 'failed':
      return `Upload failed: ${edit.error}. Your copy is kept at ${edit.localPath}.`;
    case 'stopped':
      return `Stopped. Your last changes did not reach the server; your copy is kept at ${edit.localPath}.`;
    default:
      return 'Editing in another app. Each save there is uploaded to the server.';
  }
}

function UniversalViewer({
  tabId,
  file,
  active,
  onSaved,
  onTabStateChange,
  onRegisterController,
}) {
  const dialogs = useDialogs();
  const clientRef = useRef(null);
  if (!clientRef.current) clientRef.current = createAppClient();
  const client = clientRef.current;
  const source = file?.source === 'local' ? 'local' : 'remote';
  const path = source === 'local' ? (file?.localPath || file?.path || '') : (file?.remotePath || file?.path || '');
  const profileId = file?.profileId || null;
  // What the calls name: the saved connection and where it led when the file was opened (viewer.rs `remote_profile`).
  const server = profileId && file.server ? `${profileId}|${file.server}` : profileId;
  const [meta, setMeta] = useState(null);
  const [mediaExtractedMeta, setMediaExtractedMeta] = useState(null);
  const [largeBlocked, setLargeBlocked] = useState(false);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const runningSaveRef = useRef(null);
  const [error, setError] = useState('');
  const [saveError, setSaveError] = useState('');
  const [externalEdit, setExternalEdit] = useState(() => file?.draft?.externalEdit ?? null);
  const [externalBusy, setExternalBusy] = useState(false);
  const [externalError, setExternalError] = useState('');
  const externalSessionRef = useRef(null);
  // The tab came from another window: what it held there, unsaved text included.
  const draftRef = useRef(file?.draft ?? null);
  const [changedMessage, setChangedMessage] = useState(null);
  const changedPanelRef = useRef(null);
  const resolveChangedSaveRef = useRef(null);
  const [mediaFailed, setMediaFailed] = useState(false);
  // 'preview' | 'failed' | 'hex' for office files: one way out when the preview library cannot read the file.
  const [officeView, setOfficeView] = useState('preview');
  const officeFailed = useCallback(() => setOfficeView('failed'), []);
  const [notUtf8, setNotUtf8] = useState(false);
  const eolRef = useRef('\n');
  const [content, setContent] = useState('');
  const [savedContent, setSavedContent] = useState('');
  const savedContentRef = useRef(''); // what a tab that moves right after a save takes along
  savedContentRef.current = savedContent;
  const [bytes, setBytes] = useState(() => new Uint8Array(0));
  const [rangeLoader, setRangeLoader] = useState(null);
  const [blobUrl, setBlobUrl] = useState('');
  const [partial, setPartial] = useState(false);
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [formatMode, setFormatMode] = useState('formatted');
  const editorRef = useRef(null);
  const [lineWrapping, setLineWrapping] = useState(() => getPref('editorWordWrap'));
  const [locked, setLocked] = useState(false);
  const [zoomPercent, setZoomPercent] = useState(100);
  const zoomBy = useCallback((step) => setZoomPercent((v) => Math.min(200, Math.max(50, v + step))), []);
  const rawContentRef = useRef('');
  const tempInfoRef = useRef(null);
  const blobUrlRef = useRef('');
  const activeLoadSeqRef = useRef(0);
  const loadedKeyRef = useRef('');
  const expectedFileRef = useRef(null);

  useEffect(() => {
    const session = { editId: draftRef.current?.externalEdit?.editId ?? null };
    externalSessionRef.current = session;
    let unlisten;

    if (source === 'remote') {
      listen('edit-external:state', ({ payload }) => {
        if (externalSessionRef.current !== session || !session.editId || payload.editId !== session.editId) return;
        if (payload.state === 'stopped') {
          session.editId = null;
          setExternalEdit(payload.kept ? payload : null);
        } else {
          setExternalEdit(payload);
        }
      }).then((dispose) => {
        if (externalSessionRef.current === session) unlisten = dispose;
        else dispose();
      }).catch(() => {});
    }

    return () => {
      externalSessionRef.current = null;
      unlisten?.();
      if (session.editId) client.viewer.editExternalStop(session.editId).catch(() => {});
    };
  }, [client.viewer, source]);

  const stopExternalEdit = async (session) => {
    const { keptPath } = await client.viewer.editExternalStop(session.editId);
    if (externalSessionRef.current !== session) return;
    if (keptPath || session.editId) {
      setExternalEdit(keptPath ? { state: 'stopped', localPath: keptPath } : null);
    }
    session.editId = null;
  };

  const runExternalAction = async (action) => {
    const session = externalSessionRef.current;
    if (!session || externalBusy) return;
    setExternalBusy(true);
    setExternalError('');
    try {
      if (session.editId) await stopExternalEdit(session);
      if (!action || externalSessionRef.current !== session) return;
      const payload = await client.viewer[action](source, path, server);
      if (externalSessionRef.current !== session) {
        if (payload.editId) client.viewer.editExternalStop(payload.editId).catch(() => {});
        return;
      }
      if (payload.editId) {
        session.editId = payload.editId;
        setExternalEdit(payload);
      }
    } catch (err) {
      if (externalSessionRef.current !== session) return;
      const message = String(err?.message ?? err);
      const hint = action && err?.code === 'NO_APP_FOR_TYPE' && OFFICE_EXTENSIONS.has(fileExtension(path));
      setExternalError(hint ? `${message} LibreOffice (free) can open this type.` : message);
    } finally {
      if (externalSessionRef.current === session) setExternalBusy(false);
    }
  };

  const cancelChangedSave = useCallback(() => {
    resolveChangedSaveRef.current?.(false);
    resolveChangedSaveRef.current = null;
    setChangedMessage(null);
  }, []);
  useModalFocus(changedPanelRef, { open: changedMessage != null, onEscape: cancelChangedSave });

  // A partial preview holds only the start of the file: saving it would cut the file off, so it is read-only.
  const dirty = partial === false && !notUtf8 && content !== savedContent && ['text', 'markdown', 'html'].includes(viewerKindFromPath(path, meta || {}));

  const handleToggleFormatMode = useCallback((newMode) => {
    if (newMode === formatMode) return;
    setFormatMode(newMode);
    const ext = fileExtension(path);
    if (newMode === 'formatted') {
      if (ext === 'json') {
        const formatted = respaceJson(content || rawContentRef.current, true);
        setContent(formatted);
      }
    } else if (newMode === 'raw') {
      if (ext === 'json') {
        if (content === respaceJson(rawContentRef.current, true)) {
          setContent(rawContentRef.current);
        } else {
          setContent(respaceJson(content, false));
        }
      }
    }
  }, [content, formatMode, path]);

  const cleanupBlob = useCallback(() => {
    if (blobUrlRef.current && blobUrlRef.current.startsWith('blob:')) {
      URL.revokeObjectURL(blobUrlRef.current);
      blobUrlRef.current = '';
    }
    setBlobUrl('');
  }, []);

  const cleanupTemp = useCallback(() => {
    const info = tempInfoRef.current;
    if (info?.tempId) { // a file of this PC is shown from where it is, and stays
      client.viewer.cleanupTemp({ tempId: info.tempId, path: info.path }).catch(() => {});
      tempInfoRef.current = null;
    }
  }, [client.viewer]);

  const loadMetaAndBody = useCallback(async (mode = 'auto') => {
    if (!path) {
      setLoading(false);
      return;
    }
    const loadSeq = ++activeLoadSeqRef.current;
    setLoading(true);
    setError('');
    setSaveError('');
    cancelChangedSave();
    setMediaFailed(false);
    setOfficeView('preview');
    const draft = draftRef.current;
    if (draft?.meta) {
      setMeta(draft.meta);
      expectedFileRef.current = draft.expected;
      eolRef.current = draft.eol;
      rawContentRef.current = draft.raw;
      setNotUtf8(draft.notUtf8);
      setPartial(draft.partial);
      setFormatMode(draft.formatMode);
      setSavedContent(draft.savedContent);
      setContent(draft.content);
      setLoading(false);
      return;
    }
    setNotUtf8(false);
    // Until the new text is here nothing may be saved: the old one would go over the new file as if it belonged to it.
    expectedFileRef.current = null;

    try {
      const nextMeta = await client.viewer.open(source, path, server);
      if (activeLoadSeqRef.current !== loadSeq) return;
      const stale = () => activeLoadSeqRef.current !== loadSeq;

      setMeta(nextMeta);
      const kind = viewerKindFromPath(path, nextMeta);
      const isMedia = ['image', 'video', 'audio'].includes(kind);
      const inPlace = source === 'local' && (isMedia || kind === 'archive'); // read bit by bit from the disk
      const canStreamPdf = kind === 'pdf' && typeof client.viewer.readRangeBin === 'function';
      if (!canStreamPdf && !inPlace && nextMeta.large && mode === 'auto') {
        setLargeBlocked(true);
        setContent('');
        setSavedContent('');
        setLoading(false);
        return;
      }
      setLargeBlocked(false);
      expectedFileRef.current = { size: nextMeta.size, mtime: nextMeta.mtime };

      cleanupBlob();
      cleanupTemp();
      setPartial(mode === 'partial');
      setRangeLoader(null);

      // Readers for PDF, media, office, CSV and archives fail or draw a blank pane on 0 bytes; editors can start empty.
      if (nextMeta.size === 0 && !['text', 'markdown', 'html'].includes(kind)) {
        setBytes(new Uint8Array(0));
        setLoading(false);
        return;
      }

      if (kind === 'archive') {
        if (activeLoadSeqRef.current === loadSeq) setLoading(false);
        return;
      }

      const limit = mode === 'partial' ? PARTIAL_PREVIEW_BYTES : null;
      if (['text', 'markdown', 'html', 'spreadsheet', 'docx', 'pptx', 'office-open', 'hex'].includes(kind)) {
        const readLimit = kind === 'hex' ? HEX_PREVIEW_BYTES : limit;
        // A small text came along with the answer above.
        const nextBytes = nextMeta.content
          ? Uint8Array.from(nextMeta.content)
          : await readBytes(client, source, path, nextMeta.size, readLimit, stale, server);
        if (activeLoadSeqRef.current !== loadSeq) return;

        setBytes(nextBytes);
        // The server stopped early: what is here is not the whole file, and saving it would cut the file off.
        if (readLimit === null && nextBytes.length < nextMeta.size) setPartial(nextBytes.length);
        if (['text', 'markdown', 'html'].includes(kind) || (kind === 'spreadsheet' && fileExtension(path) === 'csv')) {
          const { text: decoded, exact } = decodeEditableText(nextBytes);
          // The editor works in \n; a file that is all CRLF is shown in \n and saved back as CRLF.
          // shortcut: a file with mixed line endings is saved with \n everywhere; keep each line's ending if that matters.
          const crlf = decoded.includes('\r\n') && !/(^|[^\r])\n/.test(decoded);
          eolRef.current = crlf ? '\r\n' : '\n';
          const text = crlf ? decoded.replace(/\r\n/g, '\n') : decoded;
          setNotUtf8(!exact);
          rawContentRef.current = text;
          // JSON opens as stored: formatting on open loses digits past 2^53, drops duplicate keys and rewrites the file on save.
          setContent(text);
          setSavedContent(text);
          setFormatMode('raw');
        }
        setLoading(false);
        return;
      }

      if (kind === 'pdf') {
        if (canStreamPdf && nextMeta.size > BINARY_CHUNK_BYTES) {
          setBytes(null);
          setRangeLoader({
            size: nextMeta.size,
            read(begin, end) {
              const length = end - begin;
              // pdf.js can group adjacent chunks into a range larger than the IPC cap.
              if (length > MAX_BINARY_RANGE_BYTES) return readBinaryBytes(client.viewer, source, path, length, begin, null, server);
              return client.viewer.readRangeBin({ source, path, offset: begin, length, profileId: server }).then((r) => r.bytes);
            },
          });
          setLoading(false);
          return;
        }
        const nextBytes = await readBytes(client, source, path, nextMeta.size, limit, stale, server);
        if (activeLoadSeqRef.current !== loadSeq) return;
        setBytes(nextBytes);
        const url = bytesToBlobUrl(nextBytes, 'application/pdf');
        blobUrlRef.current = url;
        setBlobUrl(url);
        setLoading(false);
        return;
      }

      if (isMedia) {
        if ((nextMeta.size || 0) <= 40 * 1024 * 1024 && (kind === 'image' || source !== 'local')) {
          const nextBytes = await readBytes(client, source, path, nextMeta.size, null, stale, server);
          if (activeLoadSeqRef.current !== loadSeq) return;
          setBytes(nextBytes);
          const mime = mimeTypeForPath(path);
          const url = bytesToBlobUrl(nextBytes, mime);
          blobUrlRef.current = url;
          setBlobUrl(url);
          setLoading(false);
          return;
        }

        const temp = await client.viewer.materializeTemp(source, path, server);
        if (activeLoadSeqRef.current !== loadSeq) {
          if (temp?.tempId) client.viewer.cleanupTemp({ tempId: temp.tempId, path: temp.path }).catch(() => {});
          return;
        }
        tempInfoRef.current = temp;
        // The time in it: a file that was changed must not come from the cache.
        setBlobUrl(`${convertFileSrc(temp.path)}?${nextMeta.mtime ?? ''}`);
        setLoading(false);
        return;
      }

      const nextBytes = await readBytes(client, source, path, nextMeta.size, HEX_PREVIEW_BYTES, stale, server);
      if (activeLoadSeqRef.current !== loadSeq) return;
      setBytes(nextBytes);
      setLoading(false);
    } catch (rawError) {
      if (activeLoadSeqRef.current !== loadSeq) return;
      setError(String(rawError?.message || rawError));
      setLoading(false);
    }
  }, [cancelChangedSave, cleanupBlob, cleanupTemp, client, path, server, source]);

  useEffect(() => {
    if (!active && !draftRef.current) return undefined;
    const key = `${tabId}\n${source}\n${server}\n${path}`;
    if (loadedKeyRef.current === key) return undefined;
    loadedKeyRef.current = key;
    let finished = false;
    loadMetaAndBody('auto').then(() => { finished = true; }, () => {});
    return () => {
      if (finished) return;
      activeLoadSeqRef.current += 1;
      loadedKeyRef.current = '';
    };
  }, [active, loadMetaAndBody, path, server, source, tabId]);

  useEffect(() => () => {
    cleanupBlob();
    cleanupTemp();
    resolveChangedSaveRef.current?.(false);
  }, [cleanupBlob, cleanupTemp]);

  useEffect(() => {
    onTabStateChange?.(tabId, {
      isDirty: dirty,
      isLoading: loading,
      isBinary: !!meta?.binary,
      needsLargeFileConfirm: largeBlocked,
    });
  }, [dirty, largeBlocked, loading, meta?.binary, onTabStateChange, tabId]);

  const saveNow = useCallback(async (force) => {
    if (!expectedFileRef.current || loading || error || (changedMessage != null && !force)) return false;
    const loadSeq = activeLoadSeqRef.current;
    const { size, mtime } = expectedFileRef.current;
    setSaving(true);
    setChangedMessage(null);
    try {
      const saved = await client.viewer.save({
        source,
        path,
        content: eolRef.current === '\n' ? content : content.replace(/\n/g, eolRef.current),
        ...(server != null ? { profileId: server } : {}),
        expectedSize: size,
        ...(mtime != null ? { expectedMtime: mtime } : {}),
        ...(force ? { force: true } : {}),
      });
      if (loadSeq !== activeLoadSeqRef.current) return true;
      expectedFileRef.current = saved;
      savedContentRef.current = content;
      setSavedContent(content);
      setSaveError('');
      onSaved?.(tabId);
      activityLogger.log({
        category: 'editor_viewer',
        action: source === 'local' ? 'saved_local_file' : 'saved_remote_file',
        subject: path.split('/').pop() || path,
        details: `${content.length} chars saved to ${path}`,
        profileId,
        status: 'ok',
      });
      return true;
    } catch (rawError) {
      const errMsg = String(rawError?.message || rawError);
      activityLogger.log({
        category: 'editor_viewer',
        action: source === 'local' ? 'save_local_file_failed' : 'save_remote_file_failed',
        subject: path.split('/').pop() || path,
        details: errMsg,
        profileId,
        status: 'error',
      });
      if (loadSeq !== activeLoadSeqRef.current) return false;
      setSaveError(errMsg);
      if (errMsg.startsWith(REMOTE_CHANGED_PREFIX)) {
        // The workspace can be waiting for this save before closing the tab.
        return new Promise((resolve) => {
          resolveChangedSaveRef.current = resolve;
          setChangedMessage(errMsg.slice(REMOTE_CHANGED_PREFIX.length));
        });
      }
      return false;
    } finally {
      setSaving(false);
    }
  }, [changedMessage, client.viewer, content, error, loading, onSaved, path, profileId, server, source, tabId]);

  const save = useCallback(async (force = false) => {
    if (!dirty) return true;
    const loadSeq = activeLoadSeqRef.current;
    // One save at a time: this one waits, then sends only what was typed since. Overwrite is part of the waiting save.
    while (runningSaveRef.current && !force) {
      const running = runningSaveRef.current;
      const ok = await running.done;
      if (!ok || running.content === content || loadSeq !== activeLoadSeqRef.current) return ok;
    }
    const job = { content };
    runningSaveRef.current = job;
    job.done = saveNow(force).finally(() => {
      if (runningSaveRef.current === job) runningSaveRef.current = null;
    });
    return job.done;
  }, [content, dirty, saveNow]);

  const overwriteChangedFile = async () => {
    const resolve = resolveChangedSaveRef.current;
    resolveChangedSaveRef.current = null;
    resolve?.(await save(true));
  };

  const discard = useCallback(() => {
    setContent(savedContent);
  }, [savedContent]);

  const reload = useCallback(async () => {
    if (dirty && !await dialogs.confirm({
      title: 'Reload file',
      message: 'This file has unsaved changes. Reloading replaces them with the saved version.',
      confirmLabel: 'Discard and reload',
      tone: 'danger',
    })) return false;
    draftRef.current = null;
    return loadMetaAndBody('auto');
  }, [dialogs, dirty, loadMetaAndBody]);

  useEffect(() => {
    onRegisterController?.(tabId, {
      save: () => save(),
      saveSettled: () => runningSaveRef.current?.done,
      discard,
      reload,
      exportDraft: () => {
        if (loading) return draftRef.current;
        const text = !error && !largeBlocked && expectedFileRef.current && ['text', 'markdown', 'html'].includes(viewerKindFromPath(path, meta || {}));
        if (!text && !externalSessionRef.current?.editId) return null;
        return {
          ...(text && {
            meta, content, savedContent: savedContentRef.current, notUtf8, partial, formatMode,
            expected: expectedFileRef.current, eol: eolRef.current, raw: rawContentRef.current,
          }),
          ...(externalSessionRef.current?.editId && { externalEdit: { ...externalEdit, editId: externalSessionRef.current.editId } }),
        };
      },
      // The file goes on being edited in the other app; the window that has the tab now looks after it.
      handOver: () => { if (externalSessionRef.current) externalSessionRef.current.editId = null; },
      find: () => editorRef.current?.openSearch(),
      replace: () => editorRef.current?.openReplace(),
      goToLine: () => editorRef.current?.goToLine(),
      toggleLineWrapping: () => setLineWrapping((v) => !v),
      toggleReadOnly: () => setLocked((v) => !v),
      zoomIn: () => zoomBy(10),
      zoomOut: () => zoomBy(-10),
      zoomReset: () => setZoomPercent(100),
    });
    return () => onRegisterController?.(tabId, null);
  }, [content, discard, error, externalEdit, formatMode, largeBlocked, loading, meta, notUtf8, onRegisterController, partial, path, reload, save, savedContent, tabId, zoomBy]);

  const kind = viewerKindFromPath(path, meta || {});
  const openInBrowser = useCallback(async () => {
    const temp = await client.viewer.materializeTemp(source, path, server);
    tempInfoRef.current = temp;
    await client.native.openPath(temp.path);
  }, [client.native, client.viewer, path, server, source]);
  const officeKind = ['docx', 'spreadsheet', 'pptx', 'office-open'].includes(kind) && fileExtension(path) !== 'csv';
  // These Office parsers read only the zip-based formats; skip them for the old binary ones.
  const legacyOffice = officeKind && ['doc', 'xls', 'ppt'].includes(fileExtension(path));

  const editorProps = {
    editorRef, zoomPercent, onZoom: zoomBy, lineWrapping, content, setContent, readOnly: partial !== false || notUtf8 || locked,
    lineEnding: notUtf8 || partial !== false ? null : eolRef.current === '\r\n' ? 'CRLF' : 'LF',
  };
  let body = null;
  if (loading) {
    body = (
      <div className="fs-viewer-state">
        <h2>Loading {file.name || 'file'}...</h2>
      </div>
    );
  } else if (error) {
    body = (
      <div className="fs-viewer-state" role="alert">
        <h2>This file could not be opened</h2>
        <div>{error}</div>
        <Button variant="viewer" tone="primary" onClick={() => loadMetaAndBody('auto')}>
          Retry
        </Button>
      </div>
    );
  } else if (largeBlocked) {
    body = (
      <LargeFileGate
        meta={meta}
        local={source === 'local'}
        onPartial={['text', 'markdown', 'html'].includes(kind) || (kind === 'spreadsheet' && fileExtension(path) === 'csv')
          ? () => loadMetaAndBody('partial').catch((err) => setError(String(err?.message || err)))
          : null}
        onFull={() => loadMetaAndBody('full').catch((err) => setError(String(err?.message || err)))}
      />
    );
  } else if (mediaFailed && ['image', 'video', 'audio'].includes(kind)) {
    body = (
      <div className="fs-viewer-state" role="alert">
        <h2>FireSend can&apos;t show this file here.</h2>
        <div>It may be damaged, or its format does not play in this window.</div>
        <Button variant="viewer" onClick={() => openInBrowser().catch((err) => setError(String(err?.message || err)))}>Open with system app</Button>
      </div>
    );
  } else if (officeKind && officeView === 'hex') {
    body = <HexViewer bytes={bytes?.subarray(0, HEX_PREVIEW_BYTES)} />;
  } else if (officeKind && meta?.size !== 0 && (officeView === 'failed' || legacyOffice)) {
    body = (
      <div className="fs-viewer-state" role="alert">
        <h2>FireSend can&apos;t preview this file here.</h2>{' '}
        <div>
          {legacyOffice ? 'Older Office files (.doc, .xls, .ppt) do not open in this window.' : 'It may be damaged, or use a part of the format this preview does not read.'}
        </div>
        <div className="fs-viewer-state__actions">
          <Button variant="viewer" onClick={() => openInBrowser().catch((err) => setError(String(err?.message || err)))}>Open with system app</Button>
          <Button variant="viewer" onClick={() => setOfficeView('hex')}>Show as hex</Button>
        </div>
      </div>
    );
  } else if (meta?.size === 0 && !['text', 'markdown', 'html'].includes(kind)) {
    body = <div className="fs-viewer-state" role="status"><h2>This file is empty (0 bytes).</h2></div>;
  } else if (kind === 'markdown') {
    body = <TextEditorPane {...editorProps} language="markdown" splitPreview={<MarkdownPreview content={content} />} />;
  } else if (kind === 'html') {
    body = <HtmlViewer {...editorProps} onOpenBrowser={openInBrowser} />;
  } else if (kind === 'text') {
    body = <TextEditorPane {...editorProps} language={languageForPath(path)} />;
  } else if (kind === 'pdf') {
    body = <PdfViewer bytes={bytes} blobUrl={blobUrl} rangeLoader={rangeLoader} />;
  } else if (kind === 'image') {
    body = <ImageViewer src={blobUrl} meta={meta} onMetadataExtracted={setMediaExtractedMeta} onError={() => setMediaFailed(true)} />;
  } else if (kind === 'video') {
    body = <VideoViewer src={blobUrl} meta={meta} onMetadataExtracted={setMediaExtractedMeta} onError={() => setMediaFailed(true)} />;
  } else if (kind === 'audio') {
    body = <AudioViewer src={blobUrl} meta={meta} onMetadataExtracted={setMediaExtractedMeta} onError={() => setMediaFailed(true)} />;
  } else if (kind === 'docx') {
    body = <OfficeDocxViewer bytes={bytes} onFailed={officeFailed} />;
  } else if (kind === 'spreadsheet') {
    body = <SpreadsheetViewer bytes={bytes} path={path} textContent={content} onFailed={officeFailed} />;
  } else if (kind === 'pptx') {
    body = <PptxTextViewer bytes={bytes} onFailed={officeFailed} />;
  } else if (kind === 'office-open') {
    body = <OpenDocumentViewer bytes={bytes} onFailed={officeFailed} />;
  } else if (kind === 'archive') {
    body = <ArchiveInlineViewer client={client} file={file} source={source} path={path} server={server} />;
  } else {
    body = <HexViewer bytes={bytes} />;
  }

  const externalActive = Boolean(externalEdit && externalEdit.state !== 'stopped');
  return (
    <div className="fs-viewer">
      <Toolbar
        fullPath={path}
        kind={kind}
        readOnly={editorProps.readOnly || !['text', 'markdown', 'html'].includes(kind)}
        meta={meta}
        dirty={dirty}
        saving={saving}
        inspectorOpen={inspectorOpen}
        isCode={['text', 'markdown', 'html'].includes(kind) && ['json', 'javascript', 'typescript', 'html', 'css', 'xml', 'yaml', 'toml'].includes(languageForPath(path))}
        formatMode={formatMode}
        onToggleFormatMode={handleToggleFormatMode}
        onToggleInspector={() => setInspectorOpen((v) => !v)}
        onSave={() => save().catch(() => {})}
        onReload={() => reload().catch(() => {})}
        externalBusy={externalBusy}
        externalActive={externalActive}
        onEditExternal={() => runExternalAction('editExternal')}
        onOpenWith={() => runExternalAction('openWith')}
      />
      {externalEdit ? (
        <div className="fs-viewer-partial" role={['conflict', 'failed'].includes(externalEdit.state) ? 'alert' : undefined}>
          {externalEditMessage(externalEdit)}
          {externalActive ? <> <Button variant="viewer" disabled={externalBusy} onClick={() => runExternalAction()}>Stop</Button></> : null}
        </div>
      ) : null}
      {externalError ? <div className="fs-viewer-partial" role="alert">{externalError}</div> : null}
      {partial !== false ? <div className="fs-viewer-partial">{partial === true ? `Partial preview - loaded first ${formatSize(PARTIAL_PREVIEW_BYTES)}` : `The server sent only ${formatSize(partial)} of ${formatSize(meta?.size)}`}. Read-only: saving it would cut the file off.</div> : null}
      {notUtf8 ? <div className="fs-viewer-partial">This file is not UTF-8 text, so it opens read-only: saving it here would change its bytes.</div> : null}
      {locked ? <div className="fs-viewer-partial">Read-only is on. <Button variant="viewer" onClick={() => setLocked(false)}>Allow editing</Button></div> : null}
      {saveError ? (
        <div className="fs-viewer-partial" role="alert">
          Could not save: {saveError}. Your changes are still here.{' '}
          <Button variant="viewer" onClick={() => save().catch(() => {})}>Retry save</Button>
        </div>
      ) : null}
      {changedMessage != null ? createPortal(
        <ModalOverlay variant="overlay" className="fs-editor-question">
          <ModalPanel variant="card" ref={changedPanelRef} role="dialog" aria-modal="true" aria-label="File changed">
            <div className="fs-modal-body">{changedMessage}</div>
            <div className="fs-modal-footer">
              <Button variant="chrome" onClick={overwriteChangedFile}>Overwrite</Button>
              <Button variant="chrome" autoFocus onClick={cancelChangedSave}>Cancel</Button>
            </div>
          </ModalPanel>
        </ModalOverlay>,
        document.body,
      ) : null}

      <div className="fs-viewer-content">
        <div className="fs-viewer-body">
          {body}
        </div>

        {inspectorOpen ? (
          <MetadataInspector
            file={file}
            meta={meta}
            mediaInfo={mediaExtractedMeta}
            textContent={['text', 'markdown', 'html'].includes(kind) ? content : null}
            onClose={() => setInspectorOpen(false)}
          />
        ) : null}
      </div>
    </div>
  );
}

export default memo(UniversalViewer);
