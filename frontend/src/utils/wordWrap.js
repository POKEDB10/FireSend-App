// Text a server sends to a terminal, with the words that do not fit at the end of a line moved to the next one. Only for
// game consoles: they send plain lines and never ask how wide the terminal is. Shells wrap their own lines.
// shortcut: every character counts as one column and a word cut by a packet may still break; fine for a log.
/* eslint-disable-next-line no-control-regex -- escape sequences start with a control character */
const PIECES = /\x1b\[([0-9;?]*)([ -/]*[@-~])|\x1b[^[]|[\x00-\x1f]| +|[^\x00-\x20]+/g;

export function wordWrapper(cols) {
  let column = 0;
  let off = false; // The program places its cursor itself.
  return (text) => {
    if (off) return text;
    let out = '';
    for (const match of text.matchAll(PIECES)) {
      const [piece, , final] = match;
      if (piece[0] === '\x1b') {
        if (!final || !'mKhl'.includes(final)) {
          off = true;
          return out + text.slice(match.index);
        }
      } else if (piece === '\r' || piece === '\n') column = piece === '\r' ? 0 : column;
      else if (piece === '\t') column = Math.min(cols, column + 8 - (column % 8));
      else if (piece === '\b') column = Math.max(0, column - 1);
      else if (piece[0] === ' ') {
        const fits = piece.slice(0, cols - column);
        column += fits.length;
        out += fits;
        continue;
      } else if (piece >= ' ') {
        const length = [...piece].length;
        if (column > 0 && column + length > cols && length <= cols) {
          out += '\r\n';
          column = 0;
        }
        column += length;
        if (column > cols) column %= cols;
      }
      out += piece;
    }
    return out;
  };
}
