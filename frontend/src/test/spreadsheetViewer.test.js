import { describe, expect, it } from 'vitest';

function parseCsv(text = '') {
  const rows = [];
  let row = [];
  let cell = '';
  let inQuotes = false;
  for (let i = 0; i < text.length; i++) {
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
  if (cell || row.length) {
    row.push(cell.trim());
    rows.push(row);
  }
  return rows;
}

describe('Spreadsheet CSV Viewer Parsing', () => {
  it('parses standard comma-separated CSV text into rows', () => {
    const input = 'Name,Age,Role\nAlice,30,Engineer\nBob,25,Designer';
    const rows = parseCsv(input);
    expect(rows).toEqual([
      ['Name', 'Age', 'Role'],
      ['Alice', '30', 'Engineer'],
      ['Bob', '25', 'Designer'],
    ]);
  });

  it('handles quotes and escaped quotes in CSV', () => {
    const input = '"Product, Name",Price,"Note with ""quotes"""\nWidget,$10.00,"Simple, item"';
    const rows = parseCsv(input);
    expect(rows).toEqual([
      ['Product, Name', 'Price', 'Note with "quotes"'],
      ['Widget', '$10.00', 'Simple, item'],
    ]);
  });

  it('handles CRLF line endings', () => {
    const input = 'A,B\r\n1,2\r\n3,4';
    const rows = parseCsv(input);
    expect(rows).toEqual([
      ['A', 'B'],
      ['1', '2'],
      ['3', '4'],
    ]);
  });

  it('handles quoted fields containing embedded newlines without splitting rows prematurely', () => {
    const input = 'ID,Description,Status\n1,"First line\nSecond line\nThird line",Active\n2,"Single line",Pending';
    const rows = parseCsv(input);
    expect(rows).toEqual([
      ['ID', 'Description', 'Status'],
      ['1', 'First line\nSecond line\nThird line', 'Active'],
      ['2', 'Single line', 'Pending'],
    ]);
  });

  it('dynamically loads read-excel-file successfully with readSheet and default exports', async () => {
    const mod = await import('read-excel-file/browser');
    expect(typeof mod.readSheet).toBe('function');
    expect(typeof mod.default).toBe('function');
  });

  it('parses an actual binary .xlsx fixture using real read-excel-file/browser without mocks', async () => {
    const fs = await import('fs');
    const path = await import('path');
    const { fileURLToPath } = await import('url');
    const fixturePath = path.resolve(path.dirname(fileURLToPath(import.meta.url)), 'fixtures/sample.xlsx');
    const buffer = fs.readFileSync(fixturePath);
    const blob = new Blob([buffer]);

    const mod = await import('read-excel-file/browser');
    const readFn = mod.readSheet || mod.default || mod;
    const parsed = await readFn(blob, 1);

    const rows = (Array.isArray(parsed) && parsed[0] && typeof parsed[0] === 'object' && !Array.isArray(parsed[0]) && Array.isArray(parsed[0].data))
      ? parsed[0].data
      : (Array.isArray(parsed) ? parsed : []);

    expect(rows).toEqual([
      ['Item', 'Price'],
      ['Apple', 1.5],
      ['Banana', 2.75],
    ]);
  });
});
