import { useRef } from 'react';
import { formatSize } from '../../utils/displayFormat.js';
import { cleanPicture, lineColors, onAccentColor, pictureLayout } from '../../theme/themeEngine.js';

const FILES = ['assets', 'config.yml', 'index.html', 'notes.txt', 'photo.png', 'readme.md'];

/** A small FireSend window in the colours of `theme`; `large` adds the words the maker is about. */
export default function ThemePreview({ theme, large = false, onMove }) {
  const { line } = lineColors(theme);
  const picture = cleanPicture(theme.picture);
  const layout = picture && pictureLayout(picture, true);
  const image = useRef(null);
  const drag = useRef(null);

  function startDrag(event) {
    if (event.button !== 0 || drag.current) return;
    const { clientWidth: width, clientHeight: height } = event.currentTarget;
    const { naturalWidth, naturalHeight } = image.current;
    const ratio = naturalWidth / naturalHeight;
    // CSS positions a single image in the space left over, negative for a cropped image.
    let dx = width;
    let dy = height;
    if (layout.fit !== 'tile' && ratio) {
      let h = width * layout.size / 100 / ratio;
      if (layout.legacy) h = Math.min(height * 0.92, width * 0.6);
      if (layout.fit === 'cover') h = Math.max(height, width / ratio);
      if (layout.fit === 'contain') h = Math.min(height, width / ratio);
      dx -= h * ratio;
      dy -= h;
    }
    event.currentTarget.setPointerCapture(event.pointerId);
    drag.current = { id: event.pointerId, left: event.clientX, top: event.clientY, dx, dy, x: layout.x, y: layout.y };
  }

  function move(event) {
    const start = drag.current;
    if (!start || start.id !== event.pointerId) return;
    onMove({
      x: start.x + (Math.abs(start.dx) < 1 ? 0 : (event.clientX - start.left) * 100 / start.dx),
      y: start.y + (Math.abs(start.dy) < 1 ? 0 : (event.clientY - start.top) * 100 / start.dy),
    }, start);
  }

  const movable = picture && onMove;
  const files = large ? FILES : FILES.slice(0, 3);
  return (
    <div className={`fs-theme-preview${large ? ' fs-theme-preview--large' : ''}`} aria-hidden="true"
      style={{ background: theme.bg, borderColor: line, color: theme.text, cursor: movable ? 'grab' : undefined,
        touchAction: movable ? 'none' : undefined, userSelect: movable ? 'none' : undefined }}
      onPointerDown={movable ? startDrag : undefined} onPointerMove={movable ? move : undefined}
      onLostPointerCapture={() => { drag.current = null; }}>
      {movable && <img hidden alt="" ref={image} src={picture.src} />}
      {picture && (
        <div
          className="fs-theme-preview__picture"
          style={{
            backgroundImage: `url("${picture.src}")`,
            backgroundPosition: layout.backgroundPosition,
            backgroundSize: layout.backgroundSize,
            backgroundRepeat: layout.backgroundRepeat,
            opacity: picture.strength / 100,
          }}
        />
      )}
      <div className="fs-theme-preview__bar" style={{ background: theme.surface1, borderColor: line }}>
        {large ? <><b>FireSend</b><span style={{ color: theme.textSecondary }}>Connected</span></> : <i style={{ background: theme.accent }} />}
      </div>
      <div className="fs-theme-preview__lists">
        {[0, 1].map((list) => (
          <div key={list} style={{ borderColor: line }}>
            {files.map((name, i) => {
              const selected = list === 1 && i === 1;
              return large
                ? <span key={name} style={{ background: selected ? `color-mix(in srgb, ${theme.accent} 22%, transparent)` : undefined }}>{name}<small style={{ color: theme.textSecondary }}>{formatSize((i * 7 + 3) * 1000)}</small></span>
                : <i key={name} style={{ background: selected ? theme.accent : theme.textMuted, width: `${selected ? 80 : 45 + i * 12}%` }} />;
            })}
          </div>
        ))}
      </div>
      {large && (
        <div className="fs-theme-preview__foot" style={{ background: theme.surface1, borderColor: line }}>
          <span className="fs-theme-preview__progress" style={{ background: theme.surface3 }}><i style={{ background: theme.accent }} /></span>
          <span style={{ color: theme.success }}>3 done</span>
          <span style={{ color: theme.warning }}>1 waiting</span>
          <span style={{ color: theme.danger }}>1 failed</span>
          <b style={{ background: theme.accent, color: onAccentColor(theme.accent) }}>Upload</b>
        </div>
      )}
    </div>
  );
}
