import { memo, useEffect, useRef, useState } from 'react';
import AppIcon from '../components/AppIcon.jsx';
import IconButtonWithTooltip from '../components/IconButtonWithTooltip.jsx';
import { formatSize } from '../utils/displayFormat.js';

// Copied from pdfjs-dist into public/pdfjs and served by the app: character maps for CJK / CID-keyed text, the 14
// standard fonts for PDFs that do not embed them, and the JPEG 2000 / JBIG2 image decoders.
const appUrl = (rel) => new URL(rel, document.baseURI).href;
export const PDFJS_RESOURCES = {
  cMapUrl: appUrl('pdfjs/cmaps/'),
  cMapPacked: true,
  standardFontDataUrl: appUrl('pdfjs/standard_fonts/'),
  wasmUrl: appUrl('pdfjs/wasm/'),
  isEvalSupported: false,
};

const PDF_RANGE_CHUNK_BYTES = 1 << 20;

export function PdfViewer({ bytes, blobUrl, rangeLoader }) {
  const canvasRef = useRef(null);
  const containerRef = useRef(null);
  const pdfDocRef = useRef(null);

  const [numPages, setNumPages] = useState(0);
  const [currentPage, setCurrentPage] = useState(1);
  const [pageInput, setPageInput] = useState(null);
  const [zoom, setZoom] = useState(1.0);
  const [rotation, setRotation] = useState(0);
  const [fitMode, setFitMode] = useState('width'); // 'width' | 'custom'
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState(null);

  // Load the PDF document
  useEffect(() => {
    let alive = true;
    let failed = false;
    let loadingTask;
    setLoading(true);
    setError(null);

    function fail(err) {
      if (!alive || failed) return;
      failed = true;
      console.error('Failed to load PDF:', err);
      setError(String(err?.message || err));
      setLoading(false);
      destroyLoadingTask();
    }

    function destroyLoadingTask() {
      loadingTask?.destroy?.().catch(() => {});
      loadingTask = undefined;
    }

    async function loadPdf() {
      try {
        const pdfjs = await import('pdfjs-dist');
        const pdfjsWorker = await import('pdfjs-dist/build/pdf.worker.min.mjs?url');
        if (!alive) return;
        pdfjs.GlobalWorkerOptions.workerSrc = pdfjsWorker.default || pdfjsWorker;

        if (rangeLoader) {
          const firstEnd = Math.min(rangeLoader.size, PDF_RANGE_CHUNK_BYTES);
          const firstChunk = await rangeLoader.read(0, firstEnd);
          if (!alive) return;
          if (firstChunk.length !== firstEnd) throw new Error('Incomplete PDF range');

          const transport = new pdfjs.PDFDataRangeTransport(rangeLoader.size, firstChunk);
          transport.requestDataRange = async (begin, end) => {
            if (!alive || failed) return;
            try {
              const chunk = await rangeLoader.read(begin, end);
              if (!alive || failed) return;
              if (chunk.length !== end - begin) throw new Error('Incomplete PDF range');
              transport.onDataRange(begin, chunk);
            } catch (err) {
              fail(err);
            }
          };
          loadingTask = pdfjs.getDocument({
            range: transport,
            rangeChunkSize: PDF_RANGE_CHUNK_BYTES,
            disableAutoFetch: true,
            disableStream: true,
            ...PDFJS_RESOURCES,
          });
        } else if (bytes && bytes.byteLength > 0) {
          const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
          loadingTask = pdfjs.getDocument({ data: buffer, ...PDFJS_RESOURCES });
        } else if (blobUrl) {
          loadingTask = pdfjs.getDocument({ url: blobUrl, ...PDFJS_RESOURCES });
        } else {
          throw new Error('No PDF data provided');
        }

        const doc = await loadingTask.promise;
        if (!alive || failed) return;

        pdfDocRef.current = doc;
        setNumPages(doc.numPages);
        setCurrentPage(1);
        setPageInput(null);
        setLoading(false);
      } catch (err) {
        fail(err);
      }
    }

    loadPdf();

    return () => {
      alive = false;
      pdfDocRef.current = null;
      destroyLoadingTask();
    };
  }, [bytes, blobUrl, rangeLoader]);

  // Render current page to canvas
  useEffect(() => {
    const doc = pdfDocRef.current;
    const canvas = canvasRef.current;
    const container = containerRef.current;
    if (loading || error || !doc || !canvas || !container) return undefined;

    let renderSeq = 0;
    let renderTask;
    function cancelRender() {
      try {
        renderTask?.cancel();
      } catch {
        // ignore
      }
      renderTask = undefined;
    }

    async function renderPage() {
      const seq = ++renderSeq;
      cancelRender();

      try {
        const page = await doc.getPage(currentPage);
        if (seq !== renderSeq) return;
        const dpr = window.devicePixelRatio || 1;

        // Base unscaled viewport
        const unscaledViewport = page.getViewport({ scale: 1, rotation });
        let calculatedScale = zoom;

        if (fitMode === 'width') {
          const containerWidth = Math.max(300, container.clientWidth - 48);
          calculatedScale = (containerWidth / unscaledViewport.width) * zoom;
        }

        const viewport = page.getViewport({ scale: calculatedScale, rotation });
        const context = canvas.getContext('2d', { alpha: false });

        canvas.width = Math.floor(viewport.width * dpr);
        canvas.height = Math.floor(viewport.height * dpr);
        canvas.style.width = `${Math.floor(viewport.width)}px`;
        canvas.style.height = `${Math.floor(viewport.height)}px`;

        const transform = dpr !== 1 ? [dpr, 0, 0, dpr, 0, 0] : null;

        renderTask = page.render({ canvasContext: context, transform, viewport });
        await renderTask.promise;
      } catch (err) {
        if (seq === renderSeq && err?.name !== 'RenderingCancelledException') {
          console.error('PDF render error:', err);
        }
      }
    }

    renderPage();
    if (fitMode === 'width') window.addEventListener('resize', renderPage);
    return () => {
      if (fitMode === 'width') window.removeEventListener('resize', renderPage);
      renderSeq += 1;
      cancelRender();
    };
  }, [currentPage, error, fitMode, loading, rotation, zoom]);

  const handlePrevPage = () => {
    setCurrentPage((p) => Math.max(1, p - 1));
  };

  const handleNextPage = () => {
    setCurrentPage((p) => Math.min(numPages, p + 1));
  };

  const handleZoomIn = () => {
    setFitMode('custom');
    setZoom((z) => Math.min(4, +(z + 0.2).toFixed(2)));
  };

  const handleZoomOut = () => {
    setFitMode('custom');
    setZoom((z) => Math.max(0.3, +(z - 0.2).toFixed(2)));
  };

  const handleFitWidth = () => {
    setFitMode('width');
    setZoom(1.0);
  };

  const handleRotate = () => {
    setRotation((r) => (r + 90) % 360);
  };

  const commitPageInput = (input) => {
    const page = input.valueAsNumber;
    if (Number.isInteger(page)) setCurrentPage(Math.max(1, Math.min(numPages, page)));
    setPageInput(null);
  };

  const handleViewportKeyDown = (event) => {
    if (event.target instanceof HTMLInputElement || event.altKey || event.ctrlKey || event.metaKey) return;
    switch (event.key.toLowerCase()) {
      case 'pagedown': case 'arrowright': case 'j': handleNextPage(); break;
      case 'pageup': case 'arrowleft': case 'k': handlePrevPage(); break;
      case 'home': setCurrentPage(1); break;
      case 'end': setCurrentPage(numPages); break;
      case '+': case '=': handleZoomIn(); break;
      case '-': handleZoomOut(); break;
      case '0': handleFitWidth(); break;
      case 'r': handleRotate(); break;
      default: return;
    }
    event.preventDefault();
  };

  if (loading) {
    return (
      <div className="fs-viewer-state" style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', height: '100%', gap: 12 }}>
        <div style={{ animation: 'fs-spin 1s linear infinite', width: 24, height: 24, border: '2px solid var(--fs-accent)', borderTopColor: 'transparent', borderRadius: '50%' }} />
        <span style={{ color: 'var(--fs-text-dim)', fontSize: 13 }}>
          {rangeLoader ? `Opening PDF (${formatSize(rangeLoader.size)})...` : 'Loading PDF document...'}
        </span>
      </div>
    );
  }

  if (error) {
    return (
      <div className="fs-viewer-state" style={{ display: 'flex', flexDirection: 'column', alignItems: 'center', justifyContent: 'center', height: '100%', gap: 12 }}>
        <div style={{ color: 'var(--fs-danger)', fontSize: 14, fontWeight: 600 }}>Failed to load PDF</div>
        <div style={{ color: 'var(--fs-text-dim)', fontSize: 12, maxWidth: 400, textAlign: 'center' }}>{error}</div>
      </div>
    );
  }

  return (
    <div className="fs-pdf-viewer-root" style={{ display: 'flex', flexDirection: 'column', height: '100%', width: '100%', background: 'var(--fs-surface-2, #1e1e2e)' }}>
      {/* PDF Controls Toolbar */}
      <div
        className="fs-pdf-toolbar"
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          padding: '6px 14px',
          background: 'var(--fs-surface)',
          borderBottom: '1px solid var(--fs-border-soft)',
          zIndex: 10,
          gap: 12,
        }}
      >
        {/* Page navigation */}
        <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <IconButtonWithTooltip label="Previous Page" onClick={handlePrevPage} disabled={currentPage <= 1} tooltipPlacement="bottom">
            <AppIcon name="chevron-left" size={14} />
          </IconButtonWithTooltip>

          <span style={{ fontSize: 12, color: 'var(--fs-text)', minWidth: 80, textAlign: 'center', userSelect: 'none' }}>
            <input
              type="number"
              aria-label="Page number"
              min={1}
              max={numPages}
              value={pageInput ?? currentPage}
              onChange={(event) => setPageInput(event.target.value)}
              onBlur={(event) => commitPageInput(event.currentTarget)}
              onKeyDown={(event) => {
                if (event.key !== 'Enter') return;
                event.preventDefault();
                commitPageInput(event.currentTarget);
              }}
              style={{ width: '4ch', color: 'inherit', background: 'var(--fs-surface-2)', border: '1px solid var(--fs-border-soft)' }}
            />
            {' of '}{numPages}
          </span>

          <IconButtonWithTooltip label="Next Page" onClick={handleNextPage} disabled={currentPage >= numPages} tooltipPlacement="bottom">
            <AppIcon name="chevron-right" size={14} />
          </IconButtonWithTooltip>
        </div>

        {/* Zoom and rotation controls */}
        <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          <IconButtonWithTooltip label="Zoom Out (-)" onClick={handleZoomOut} tooltipPlacement="bottom">
            <AppIcon name="zoom-out" size={14} />
          </IconButtonWithTooltip>

          <span style={{ fontSize: 11, fontWeight: 600, minWidth: 46, textAlign: 'center', color: 'var(--fs-text)' }}>
            {fitMode === 'width' ? 'Fit width' : `${Math.round(zoom * 100)}%`}
          </span>

          <IconButtonWithTooltip label="Zoom In (+)" onClick={handleZoomIn} tooltipPlacement="bottom">
            <AppIcon name="zoom-in" size={14} />
          </IconButtonWithTooltip>

          <IconButtonWithTooltip label="Fit width" onClick={handleFitWidth} tooltipPlacement="bottom">
            <AppIcon name="fit" size={14} />
          </IconButtonWithTooltip>

          <IconButtonWithTooltip label="Rotate 90° (R)" onClick={handleRotate} tooltipPlacement="bottom">
            <AppIcon name="rotate-cw" size={14} />
          </IconButtonWithTooltip>
        </div>
      </div>

      {/* Canvas page container */}
      <div
        ref={containerRef}
        className="fs-pdf-page-viewport"
        tabIndex={0}
        aria-label="PDF page"
        onKeyDown={handleViewportKeyDown}
        style={{
          flex: 1,
          minHeight: 0,
          overflow: 'auto',
          display: 'flex',
          justifyContent: 'center',
          padding: '24px 16px',
        }}
      >
        <span role="status" style={{ position: 'absolute', clipPath: 'inset(50%)' }}>
          Page {currentPage} of {numPages}
        </span>
        <div
          style={{
            display: 'inline-block',
            boxShadow: '0 8px 32px rgba(0, 0, 0, 0.45), 0 2px 8px rgba(0, 0, 0, 0.25)',
            borderRadius: 4,
            background: '#ffffff',
            overflow: 'hidden',
            height: 'fit-content',
          }}
        >
          <canvas ref={canvasRef} style={{ display: 'block' }} />
        </div>
      </div>
    </div>
  );
}

export default memo(PdfViewer);
