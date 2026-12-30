import { memo, useCallback, useEffect, useRef, useState } from 'react';
import AppIcon from '../components/AppIcon.jsx';
import IconButtonWithTooltip from '../components/IconButtonWithTooltip.jsx';
import { formatSize } from '../utils/displayFormat.js';

export function ImageViewer({ src, meta, onMetadataExtracted, onError }) {
  const [zoom, setZoom] = useState(1);
  const [rotation, setRotation] = useState(0);
  const [fitMode, setFitMode] = useState(true);
  const [naturalSize, setNaturalSize] = useState(null);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [isDragging, setIsDragging] = useState(false);
  const dragStartRef = useRef({ x: 0, y: 0, panX: 0, panY: 0 });
  const stageRef = useRef(null);

  const handleImageLoad = useCallback((event) => {
    const img = event.target;
    const width = img.naturalWidth;
    const height = img.naturalHeight;
    const megapixels = width && height ? ((width * height) / 1_000_000).toFixed(2) : null;
    const aspect = width && height ? (width / height).toFixed(2) : null;
    const info = { width, height, megapixels, aspect };
    setNaturalSize(info);
    onMetadataExtracted?.(info);
  }, [onMetadataExtracted]);

  const handleZoomIn = () => {
    setFitMode(false);
    setZoom((z) => Math.min(10, +(z + 0.25).toFixed(2)));
  };

  const handleZoomOut = () => {
    setFitMode(false);
    setZoom((z) => Math.max(0.1, +(z - 0.25).toFixed(2)));
  };

  const handleZoom100 = () => {
    setFitMode(false);
    setZoom(1);
    setPan({ x: 0, y: 0 });
  };

  const handleFit = () => {
    setFitMode(true);
    setZoom(1);
    setPan({ x: 0, y: 0 });
  };

  const handleRotate = () => {
    setRotation((r) => (r + 90) % 360);
  };

  // Not `onWheel`: React's wheel listener is passive, so the picture scrolled while it was zoomed.
  useEffect(() => {
    const stage = stageRef.current;
    const zoomByWheel = (e) => {
      e.preventDefault();
      if (!e.deltaY) return;
      setFitMode(false);
      const delta = e.deltaY < 0 ? 0.15 : -0.15;
      setZoom((z) => Math.max(0.1, Math.min(10, +(z + delta).toFixed(2))));
    };
    stage.addEventListener('wheel', zoomByWheel, { passive: false });
    return () => stage.removeEventListener('wheel', zoomByWheel);
  }, []);

  const handleMouseDown = (e) => {
    if (e.button !== 0 || fitMode) return;
    setIsDragging(true);
    dragStartRef.current = {
      x: e.clientX,
      y: e.clientY,
      panX: pan.x,
      panY: pan.y,
    };
  };

  const handleMouseMove = (e) => {
    if (!isDragging) return;
    const dx = e.clientX - dragStartRef.current.x;
    const dy = e.clientY - dragStartRef.current.y;
    setPan({
      x: dragStartRef.current.panX + dx,
      y: dragStartRef.current.panY + dy,
    });
  };

  const handleMouseUp = () => {
    setIsDragging(false);
  };

  const handleKeyDown = (e) => {
    if (e.ctrlKey || e.metaKey || e.altKey || ['INPUT', 'TEXTAREA', 'SELECT'].includes(e.target?.tagName)) return;
    switch (e.key) {
      case '+':
      case '=':
        e.preventDefault();
        handleZoomIn();
        break;
      case '-':
      case '_':
        e.preventDefault();
        handleZoomOut();
        break;
      case '0':
        e.preventDefault();
        handleZoom100();
        break;
      case 'r':
      case 'R':
        e.preventDefault();
        handleRotate();
        break;
      case 'f':
      case 'F':
        e.preventDefault();
        handleFit();
        break;
      default:
        break;
    }
  };

  useEffect(() => {
    const onGlobalUp = () => setIsDragging(false);
    window.addEventListener('mouseup', onGlobalUp);
    return () => window.removeEventListener('mouseup', onGlobalUp);
  }, []);

  const transformStyle = fitMode
    ? {
        maxWidth: '90%',
        maxHeight: '90%',
        objectFit: 'contain',
        transform: `rotate(${rotation}deg)`,
        transition: 'transform 120ms ease-out',
        willChange: 'transform',
      }
    : {
        transform: `translate3d(${pan.x}px, ${pan.y}px, 0) scale(${zoom}) rotate(${rotation}deg)`,
        cursor: isDragging ? 'grabbing' : 'grab',
        transition: isDragging ? 'none' : 'transform 120ms ease-out',
        willChange: 'transform',
      };

  return (
    <div
      className="fs-viewer-media fs-viewer-media--image"
      tabIndex={0}
      onKeyDown={handleKeyDown}
      style={{ outline: 'none' }}
    >
      <div className="fs-viewer-media__controls">
        <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <IconButtonWithTooltip label="Zoom Out (-)" onClick={handleZoomOut} tooltipPlacement="bottom">
            <AppIcon name="zoom-out" size={14} />
          </IconButtonWithTooltip>
          <span style={{ fontSize: 11, fontWeight: 600, minWidth: 42, textAlign: 'center', color: 'var(--fs-text)' }}>
            {fitMode ? 'Fit' : `${Math.round(zoom * 100)}%`}
          </span>
          <IconButtonWithTooltip label="Zoom In (+)" onClick={handleZoomIn} tooltipPlacement="bottom">
            <AppIcon name="zoom-in" size={14} />
          </IconButtonWithTooltip>
          <IconButtonWithTooltip label="100% Size (0)" onClick={handleZoom100} tooltipPlacement="bottom">
            <AppIcon name="zoom-reset" size={14} />
          </IconButtonWithTooltip>
          <IconButtonWithTooltip label="Fit to Screen (F)" onClick={handleFit} tooltipPlacement="bottom">
            <AppIcon name="fit" size={14} />
          </IconButtonWithTooltip>
          <IconButtonWithTooltip label="Rotate 90° (R)" onClick={handleRotate} tooltipPlacement="bottom">
            <AppIcon name="rotate-cw" size={14} />
          </IconButtonWithTooltip>
        </div>

        {naturalSize?.width && naturalSize?.height ? (
          <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 11, color: 'var(--fs-muted)', marginLeft: 'auto' }}>
            <span>{naturalSize.width} × {naturalSize.height} px</span>
            <span>({naturalSize.megapixels} MP)</span>
            {meta?.size ? <span>{formatSize(meta.size)}</span> : null}
          </div>
        ) : null}
      </div>

      <div
        ref={stageRef}
        className="fs-viewer-media__stage"
        onMouseDown={handleMouseDown}
        onMouseMove={handleMouseMove}
        onMouseUp={handleMouseUp}
        style={{ overflow: fitMode ? 'hidden' : 'auto', userSelect: 'none' }}
      >
        <img
          src={src}
          alt={meta?.name || 'Preview'}
          decoding="async"
          loading="eager"
          onLoad={handleImageLoad}
          onError={onError}
          style={transformStyle}
          draggable={false}
        />
      </div>
    </div>
  );
}

export default memo(ImageViewer);
