import { formatSize } from '../utils/displayFormat.js';
import { memo, useMemo, useState } from 'react';
import { Button } from '../components/ui/Button.jsx';

const BYTES_PER_ROW = 16;
const ROWS_PER_PAGE = 512; // 8 KB per page (fast, crisp, sub-1ms DOM update)

export function HexViewer({ bytes = [], offset = 0 }) {
  const [page, setPage] = useState(0);

  const byteValues = useMemo(() => {
    if (bytes instanceof Uint8Array) return bytes;
    return new Uint8Array(bytes || []);
  }, [bytes]);

  const totalRows = Math.ceil(byteValues.length / BYTES_PER_ROW);
  const totalPages = Math.max(1, Math.ceil(totalRows / ROWS_PER_PAGE));
  const currentPage = Math.min(page, totalPages - 1);

  const startRow = currentPage * ROWS_PER_PAGE;
  const endRow = Math.min(totalRows, startRow + ROWS_PER_PAGE);

  const rows = useMemo(() => {
    const list = [];
    for (let r = startRow; r < endRow; r += 1) {
      const byteStart = r * BYTES_PER_ROW;
      const slice = byteValues.subarray(byteStart, Math.min(byteValues.length, byteStart + BYTES_PER_ROW));
      const hexParts = [];
      const asciiParts = [];

      for (let i = 0; i < slice.length; i += 1) {
        const b = slice[i];
        hexParts.push(b.toString(16).padStart(2, '0'));
        asciiParts.push(b >= 32 && b <= 126 ? String.fromCharCode(b) : '.');
      }

      list.push({
        offset: offset + byteStart,
        hex: hexParts.join(' '),
        ascii: asciiParts.join(''),
      });
    }
    return list;
  }, [byteValues, endRow, offset, startRow]);

  return (
    <div className="fs-viewer-hex-container" style={{ display: 'flex', flexDirection: 'column', height: '100%' }}>
      {totalPages > 1 ? (
        <div
          className="fs-viewer-hex__nav"
        >
          <Button
            disabled={currentPage === 0}
            onClick={() => setPage((p) => Math.max(0, p - 1))} variant="chrome"
          >
            Previous
          </Button>

          <span style={{ color: 'var(--fs-text-dim)' }}>
            Page {currentPage + 1} of {totalPages} ({formatSize(byteValues.length, 'bytes')})
          </span>

          <Button
            disabled={currentPage >= totalPages - 1}
            onClick={() => setPage((p) => Math.min(totalPages - 1, p + 1))} variant="chrome"
          >
            Next
          </Button>
        </div>
      ) : null}

      <div className="fs-viewer-hex" style={{ flex: 1, overflowY: 'auto' }}>
        {rows.map((row) => (
          <div className="fs-viewer-hex__row" key={row.offset}>
            <span>{row.offset.toString(16).padStart(8, '0')}</span>
            <code>{row.hex.padEnd(16 * 3 - 1, ' ')}</code>
            <span>{row.ascii}</span>
          </div>
        ))}
      </div>
    </div>
  );
}

export default memo(HexViewer);
