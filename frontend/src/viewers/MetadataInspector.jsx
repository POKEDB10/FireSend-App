import { memo } from 'react';
import AppIcon from '../components/AppIcon.jsx';
import { IconButton } from '../components/ui/Button.jsx';
import { formatSize } from '../utils/displayFormat.js';

function formatTimestamp(value) {
  if (!value) return '-';
  try {
    const raw = Number(value);
    if (!raw || !Number.isFinite(raw)) return String(value);
    const ms = raw < 1e10 ? raw * 1000 : raw;
    const date = new Date(ms);
    return `${date.toLocaleDateString()} ${date.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit', second: '2-digit' })}`;
  } catch {
    return '-';
  }
}

function Facts({ title, rows }) {
  return (
    <section>
      <h3>{title}</h3>
      <dl>
        {rows.filter(Boolean).map(([label, value, mono]) => (
          <div key={label}><dt>{label}</dt><dd className={mono ? 'fs-mono' : undefined}>{value}</dd></div>
        ))}
      </dl>
    </section>
  );
}

export function MetadataInspector({ file, meta, mediaInfo, textContent, onClose }) {
  const size = meta?.size ?? file?.size ?? 0;
  const text = typeof textContent === 'string' ? textContent : null;
  return (
    <aside className="fs-inspector" aria-label="File details">
      <header>
        <h2>File details</h2>
        <IconButton variant="icon" onClick={onClose} aria-label="Close file details" title="Close file details">
          <AppIcon name="close" size={14} />
        </IconButton>
      </header>
      <Facts title="File" rows={[
        ['Name', meta?.name || file?.name || 'File'],
        meta?.mime && ['Type', meta.mime],
        ['Size', `${formatSize(size)} (${formatSize(size, 'bytes')})`],
        file?.mtime && ['Modified', formatTimestamp(file.mtime)],
        ['Place', file?.source === 'local' ? 'This PC' : 'Server'],
        ['Path', file?.remotePath || file?.localPath || file?.path || meta?.path || '', true],
      ]} />
      {mediaInfo && (
        <Facts title="Media" rows={[
          mediaInfo.width && mediaInfo.height && ['Size', `${mediaInfo.width} x ${mediaInfo.height} px`],
          mediaInfo.megapixels && ['Megapixels', mediaInfo.megapixels],
          mediaInfo.aspect && ['Aspect ratio', `${mediaInfo.aspect} : 1`],
          mediaInfo.duration && ['Length', `${mediaInfo.duration.toFixed(1)} s`],
          mediaInfo.avgBitrateKbps && ['Bit rate', `about ${mediaInfo.avgBitrateKbps} kbps`],
        ]} />
      )}
      {text !== null && (
        <Facts title="Text" rows={[
          ['Lines', text.split('\n').length.toLocaleString()],
          ['Words', (text.trim() ? text.trim().split(/\s+/).length : 0).toLocaleString()],
          ['Characters', text.length.toLocaleString()],
        ]} />
      )}
    </aside>
  );
}

export default memo(MetadataInspector);
