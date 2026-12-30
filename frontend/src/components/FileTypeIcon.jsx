import { memo, useMemo } from 'react';
import { usePref } from '../services/prefs.js';

const IMAGE_EXTENSIONS = new Set(['png', 'jpg', 'jpeg', 'gif', 'bmp', 'webp', 'svg', 'ico', 'heic']);
const VIDEO_EXTENSIONS = new Set(['mp4', 'mkv', 'mov', 'avi', 'webm', 'm4v']);
const AUDIO_EXTENSIONS = new Set(['mp3', 'wav', 'flac', 'aac', 'ogg', 'm4a']);
// Kept in parity with the backend's classify_archive (archive.rs) so every
// browsable archive gets the dedicated archive glyph.
const ARCHIVE_EXTENSIONS = new Set([
  'zip', 'rar', '7z', 'tar', 'tgz', 'gz', 'bz2', 'xz', 'jar',
  'tar.gz', 'tar.bz2', 'tar.xz', 'tar.zst', 'tbz2', 'txz', 'tzst', 'zst',
]);
const CODE_EXTENSIONS = new Set(['js', 'jsx', 'ts', 'tsx', 'json', 'html', 'css', 'scss', 'md', 'py', 'php', 'rs', 'go', 'java', 'c', 'cpp', 'h', 'cs', 'sh', 'yaml', 'yml', 'toml', 'xml']);

function extensionFromName(name) {
  const value = String(name || '').toLowerCase();
  if (value.endsWith('.tar.gz')) return 'tar.gz';
  if (value.endsWith('.tar.bz2')) return 'tar.bz2';
  if (value.endsWith('.tar.xz')) return 'tar.xz';
  const index = value.lastIndexOf('.');
  if (index === -1 || index === value.length - 1) return '';
  return value.slice(index + 1);
}

function iconSpec(entryType, name) {
  if (entryType === 'dir') {
    return {
      kind: 'folder',
      label: '',
      fill: '#f2bf63',
      accent: '#d9951f',
      border: '#7a5620',
    };
  }

  const ext = extensionFromName(name);
  if (ext === 'pdf') return { kind: 'file', label: 'PDF', fill: '#f15b5b', accent: '#ffd3d3', border: '#7d2323' };
  if (ext === 'doc' || ext === 'docx' || ext === 'rtf') return { kind: 'file', label: 'DOC', fill: '#3e78db', accent: '#dde9ff', border: '#1d4288' };
  if (ext === 'xls' || ext === 'xlsx' || ext === 'csv') return { kind: 'file', label: 'XLS', fill: '#2e9b57', accent: '#daf5e4', border: '#18552f' };
  if (ext === 'ppt' || ext === 'pptx') return { kind: 'file', label: 'PPT', fill: '#dc7a31', accent: '#ffe6cf', border: '#7f4215' };
  if (IMAGE_EXTENSIONS.has(ext)) return { kind: 'file', label: 'IMG', fill: '#43a7c6', accent: '#d7f5ff', border: '#17556a' };
  if (VIDEO_EXTENSIONS.has(ext)) return { kind: 'file', label: 'VID', fill: '#7a6ae0', accent: '#e3ddff', border: '#41318f' };
  if (AUDIO_EXTENSIONS.has(ext)) return { kind: 'file', label: 'AUD', fill: '#2fa89d', accent: '#d8fff8', border: '#15615b' };
  if (ARCHIVE_EXTENSIONS.has(ext)) {
    // Compound extensions get a faithful label (tar.gz -> TGZ, tar.bz2 -> TBZ2,
    // tar.xz -> TXZ, tar.zst -> TZST); single-segment exts use the first 3 chars.
    const label = ext.startsWith('tar.') ? `T${ext.slice(4).toUpperCase()}` : ext.toUpperCase().slice(0, 3);
    return { kind: 'archive', label, fill: '#d2a33a', accent: '#fff1cc', border: '#6d5315' };
  }
  if (CODE_EXTENSIONS.has(ext)) return { kind: 'file', label: ext.toUpperCase().slice(0, 3), fill: '#3aa56d', accent: '#dff8e9', border: '#1c5a3a' };
  if (ext === 'txt' || ext === 'log' || ext === 'ini' || ext === 'conf') return { kind: 'file', label: 'TXT', fill: '#7f8997', accent: '#eef2f7', border: '#424b57' };
  if (ext === 'exe' || ext === 'msi' || ext === 'bat' || ext === 'cmd') return { kind: 'file', label: 'APP', fill: '#8b67d8', accent: '#e8ddff', border: '#4a2a8b' };
  return { kind: 'file', label: ext ? ext.toUpperCase().slice(0, 3) : 'FILE', fill: '#8c96a5', accent: '#eef1f5', border: '#49515d' };
}

function FolderIcon({ size, spec }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" style={{ display: 'block', flexShrink: 0 }}>
      <path d="M3 8.25A2.25 2.25 0 0 1 5.25 6h4l1.7 1.6h7.8A2.25 2.25 0 0 1 21 9.85v7.9A2.25 2.25 0 0 1 18.75 20h-13.5A2.25 2.25 0 0 1 3 17.75z" fill={spec.fill} />
      <path d="M3.9 9.2h16.2" stroke={spec.border} strokeWidth="1.1" strokeLinecap="round" />
      <path d="M3.8 10.3c0-.92.75-1.67 1.67-1.67h13.06c.92 0 1.67.75 1.67 1.67v7.34c0 .92-.75 1.66-1.67 1.66H5.47c-.92 0-1.67-.74-1.67-1.66z" fill={spec.accent} opacity="0.34" />
      <path d="M3 8.25A2.25 2.25 0 0 1 5.25 6h4l1.7 1.6h7.8A2.25 2.25 0 0 1 21 9.85v7.9A2.25 2.25 0 0 1 18.75 20h-13.5A2.25 2.25 0 0 1 3 17.75z" fill="none" stroke={spec.border} strokeWidth="1.1" />
    </svg>
  );
}

function FileIcon({ size, spec }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" style={{ display: 'block', flexShrink: 0 }}>
      <path d="M6 2.75h8.1l3.9 3.9V19.5A1.75 1.75 0 0 1 16.25 21h-10.5A1.75 1.75 0 0 1 4 19.25V4.5A1.75 1.75 0 0 1 5.75 2.75z" fill="#f8fbff" />
      <path d="M14.1 2.75v3.9a1 1 0 0 0 1 1H19" fill={spec.accent} />
      <path d="M6 2.75h8.1l3.9 3.9V19.5A1.75 1.75 0 0 1 16.25 21h-10.5A1.75 1.75 0 0 1 4 19.25V4.5A1.75 1.75 0 0 1 5.75 2.75z" fill="none" stroke={spec.border} strokeWidth="1.05" />
      <path d="M14.1 2.75v3.9a1 1 0 0 0 1 1H19" fill="none" stroke={spec.border} strokeWidth="1.05" />
      <rect x="5.6" y="12.5" width="12.8" height="5.1" rx="1.25" fill={spec.fill} />
      <text x="12" y="16.25" textAnchor="middle" fontSize="4.1" fontWeight="800" fill="white" style={{ letterSpacing: '0.03em', fontFamily: 'Segoe UI, Arial, sans-serif' }}>
        {spec.label}
      </text>
    </svg>
  );
}

// Compressed-container glyph. The two strongest "archive" cues, stacked:
//   1) Horizontal bands across the file body — reads as layered/packed content
//      (the classic "files squashed together" metaphor). Distinct from the
//      single solid band of FileIcon at a glance.
//   2) A vertical binding/seam stripe through the middle with tick marks —
//      reads as a seal or binding holding the contents compressed.
function ArchiveIcon({ size, spec }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" style={{ display: 'block', flexShrink: 0 }}>
      <path d="M6 2.75h8.1l3.9 3.9V19.5A1.75 1.75 0 0 1 16.25 21h-10.5A1.75 1.75 0 0 1 4 19.25V4.5A1.75 1.75 0 0 1 5.75 2.75z" fill="#f8fbff" />
      <path d="M14.1 2.75v3.9a1 1 0 0 0 1 1H19" fill={spec.accent} />
      <path d="M6 2.75h8.1l3.9 3.9V19.5A1.75 1.75 0 0 1 16.25 21h-10.5A1.75 1.75 0 0 1 4 19.25V4.5A1.75 1.75 0 0 1 5.75 2.75z" fill="none" stroke={spec.border} strokeWidth="1.05" />
      <path d="M14.1 2.75v3.9a1 1 0 0 0 1 1H19" fill="none" stroke={spec.border} strokeWidth="1.05" />
      {/* Stacked horizontal content bands — the "layered/packed" cue */}
      <rect x="6.4" y="8.2" width="11.2" height="1.5" rx="0.5" fill={spec.fill} opacity="0.85" />
      <rect x="6.4" y="10.4" width="11.2" height="1.5" rx="0.5" fill={spec.fill} opacity="0.6" />
      <rect x="6.4" y="12.6" width="11.2" height="1.5" rx="0.5" fill={spec.fill} opacity="0.85" />
      {/* Vertical binding seam across the middle, with tick marks = sealed/compressed */}
      <rect x="11.35" y="7.6" width="1.3" height="7.0" rx="0.4" fill={spec.border} opacity="0.9" />
      <rect x="11.55" y="8.4" width="0.9" height="0.45" rx="0.2" fill={spec.accent} />
      <rect x="11.55" y="11.05" width="0.9" height="0.45" rx="0.2" fill={spec.accent} />
      <rect x="11.55" y="13.7" width="0.9" height="0.45" rx="0.2" fill={spec.accent} />
      {/* Format label band */}
      <rect x="5.6" y="15.6" width="12.8" height="3.6" rx="1.1" fill={spec.fill} />
      <text x="12" y="18.2" textAnchor="middle" fontSize="3.6" fontWeight="800" fill="white" style={{ letterSpacing: '0.04em', fontFamily: 'Segoe UI, Arial, sans-serif' }}>
        {spec.label}
      </text>
    </svg>
  );
}

function FileTypeIcon({ entryType = 'file', name = '', size = 18 }) {
  const spec = useMemo(() => iconSpec(entryType, name), [entryType, name]);
  if (!usePref('fileIcons')) return null;
  if (spec.kind === 'folder') {
    return <FolderIcon size={size} spec={spec} />;
  }
  if (spec.kind === 'archive') {
    return <ArchiveIcon size={size} spec={spec} />;
  }
  return <FileIcon size={size} spec={spec} />;
}

export default memo(FileTypeIcon);
