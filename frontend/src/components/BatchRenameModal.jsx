import React, { useState, useEffect, useMemo, useRef } from 'react';
import { createPortal } from 'react-dom';
import AppIcon from './AppIcon.jsx';
import { createAppClient } from '../client/appClient.js';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Checkbox, Radio } from './ui/Checkbox.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';
import { orderRenames } from '../utils/renameOrder.js';

export default function BatchRenameModal({
  isOpen = false,
  onClose,
  isRemote = false,
  parentPath = '/',
  files = [],
  confirmRename,
  onRenameSuccess,
  onStopped,
}) {
  const client = useMemo(() => createAppClient(), []);
  const [mode, setMode] = useState('replace'); // 'replace', 'prefix_suffix', 'numbering', 'case', 'extension'

  // Mode 1: Replace / Regex
  const [findText, setFindText] = useState('');
  const [replaceText, setReplaceText] = useState('');
  const [useRegex, setUseRegex] = useState(false);
  const [caseSensitive, setCaseSensitive] = useState(false);

  // Mode 2: Prefix or suffix
  const [prefix, setPrefix] = useState('');
  const [suffix, setSuffix] = useState('');

  // Mode 3: Numbering
  const [numberBase, setNumberBase] = useState('file_');
  const [startNumber, setStartNumber] = useState(1);
  const [padDigits, setPadDigits] = useState(3);

  // Mode 4: Case
  const [caseType, setCaseType] = useState('lowercase'); // 'lowercase', 'uppercase', 'title', 'kebab', 'snake'

  // Mode 5: Extension
  const [newExtension, setNewExtension] = useState('');

  // Execution state
  const [isExecuting, setIsExecuting] = useState(false);
  const [progress, setProgress] = useState(0);
  const [errorMessage, setErrorMessage] = useState(null);
  // Some files were renamed before an error: the names shown here are out of date.
  const [stopped, setStopped] = useState(false);
  useEffect(() => {
    if (isOpen) {
      setErrorMessage(null);
      setStopped(false);
    }
  }, [isOpen]);

  let badPattern = '';
  if (mode === 'replace' && useRegex && findText) {
    try {
      new RegExp(findText);
    } catch (err) {
      badPattern = String(err?.message || err);
    }
  }

  // Compute preview renames
  const previewItems = useMemo(() => {
    return files.map((file, idx) => {
      const original = typeof file === 'string' ? file : file?.name || '';
      const dotIdx = original.lastIndexOf('.');
      const baseName = dotIdx > 0 ? original.slice(0, dotIdx) : original;
      const ext = dotIdx > 0 ? original.slice(dotIdx) : '';

      let nextName = original;

      if (mode === 'replace') {
        if (findText) {
          try {
            if (useRegex) {
              const flags = caseSensitive ? 'g' : 'gi';
              const re = new RegExp(findText, flags);
              nextName = original.replace(re, replaceText);
            } else {
              if (caseSensitive) {
                nextName = original.replaceAll(findText, () => replaceText);
              } else {
                const escaped = findText.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
                const re = new RegExp(escaped, 'gi');
                nextName = original.replace(re, () => replaceText);
              }
            }
          } catch {
            nextName = original;
          }
        }
      } else if (mode === 'prefix_suffix') {
        nextName = `${prefix}${baseName}${suffix}${ext}`;
      } else if (mode === 'numbering') {
        const numStr = String(startNumber + idx).padStart(padDigits, '0');
        nextName = `${numberBase}${numStr}${ext}`;
      } else if (mode === 'case') {
        let transformed = baseName;
        if (caseType === 'lowercase') transformed = baseName.toLowerCase();
        else if (caseType === 'uppercase') transformed = baseName.toUpperCase();
        else if (caseType === 'title') {
          transformed = baseName.replace(/\w\S*/g, (w) => w.charAt(0).toUpperCase() + w.substr(1).toLowerCase());
        } else if (caseType === 'kebab') {
          transformed = baseName.replace(/\s+/g, '-').replace(/_/g, '-').toLowerCase();
        } else if (caseType === 'snake') {
          transformed = baseName.replace(/\s+/g, '_').replace(/-/g, '_').toLowerCase();
        }
        nextName = `${transformed}${ext}`;
      } else if (mode === 'extension') {
        if (newExtension) {
          const cleanExt = newExtension.startsWith('.') ? newExtension : `.${newExtension}`;
          nextName = `${baseName}${cleanExt}`;
        }
      }

      return {
        original,
        path: file?.path,
        newName: nextName.trim() ? nextName : original,
        changed: original !== nextName && Boolean(nextName.trim()),
      };
    });
  }, [files, mode, findText, replaceText, useRegex, caseSensitive, prefix, suffix, numberBase, startNumber, padDigits, caseType, newExtension]);

  // Windows keeps one file per name, whatever the letter case.
  const windows = !isRemote && parentPath.includes('\\');
  const separator = windows ? '\\' : '/';
  const prefixOf = (item) => (item.path?.endsWith(item.original)
    ? item.path.slice(0, -item.original.length)
    : `${parentPath}${parentPath.endsWith(separator) ? '' : separator}`);
  const keyOf = (item, name) => (windows ? `${item.prefix}${name}`.toLowerCase() : `${item.prefix}${name}`);
  let nameUsedTwice = '';
  const names = new Set();
  for (const item of previewItems) {
    const key = keyOf({ prefix: prefixOf(item) }, item.newName);
    if (names.has(key)) nameUsedTwice = item.newName;
    names.add(key);
  }

  const handleExecute = async () => {
    if (confirmRename && !await confirmRename(files.filter((_, i) => previewItems[i].changed))) return;
    setIsExecuting(true);
    setErrorMessage(null);
    setProgress(0);

    const changedItems = previewItems.filter((item) => item.changed).map((item) => ({ ...item, prefix: prefixOf(item) }));
    if (changedItems.length === 0) {
      setIsExecuting(false);
      onClose();
      return;
    }

    const steps = orderRenames(changedItems, keyOf);
    // Each rename on a server waits for its answers. Unless a new name is still another file's old one, the order does not matter; a few go one by one.
    const oldNames = new Set(steps.map((item) => keyOf(item, item.original)));
    const atOnce = isRemote && steps.length > 8 && !steps.some((item) => oldNames.has(keyOf(item, item.newName))) ? 4 : 1;
    let next = 0;
    let done = 0;
    let failed = null;
    const work = async () => {
      while (next < steps.length && !failed) {
        const item = steps[next];
        next += 1;
        try {
          if (isRemote) {
            await client.remote.rename(item.prefix.slice(0, -1) || '/', item.original, item.newName);
          } else {
            await client.local.rename(`${item.prefix}${item.original}`, item.newName);
          }
          done += 1;
          setProgress(Math.round((done / steps.length) * 100));
        } catch (err) {
          failed ??= { err, item };
        }
      }
    };
    try {
      await Promise.all(Array.from({ length: atOnce }, work));
      if (failed) throw failed.err;
      onRenameSuccess?.();
      onClose();
    } catch (err) {
      const message = String(err?.message || err);
      setErrorMessage(done ? `Stopped at "${failed?.item.original}" after ${done} of ${steps.length} renames: ${message} Close this window and select the rest again.` : message);
      if (done) {
        setStopped(true);
        onStopped?.();
      }
    } finally {
      setIsExecuting(false);
    }
  };

  const panelRef = useRef(null);
  // The renames go on without the window, and nothing would say how they ended.
  const close = isExecuting ? () => {} : onClose;
  useModalFocus(panelRef, { open: isOpen, onEscape: close });

  if (!isOpen) return null;

  const changed = previewItems.filter((item) => item.changed).length;
  const content = (
    <ModalOverlay variant="overlay" onClick={close}>
      <ModalPanel
        variant="card" size="lg"
        ref={panelRef} role="dialog" aria-modal="true" aria-labelledby="fs-batch-rename-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="fs-modal-header">
          <h3 id="fs-batch-rename-title" className="fs-modal-title">Rename files</h3>
          <IconButton variant="icon" onClick={close} aria-label="Close" title="Close" disabled={isExecuting}>
            <AppIcon name="close" size={14} />
          </IconButton>
        </div>

        <div className="fs-modal-body">
          <div>{isRemote ? 'Server' : 'Local'} <code>{parentPath}</code></div>
          <div className="fs-modal-tabs">
            {[
              { id: 'replace', label: 'Find and replace' },
              { id: 'prefix_suffix', label: 'Prefix or suffix' },
              { id: 'numbering', label: 'Numbering' },
              { id: 'case', label: 'Change case' },
              { id: 'extension', label: 'Extension' },
            ].map((tab) => (
              <Button
                key={tab.id} aria-pressed={mode === tab.id}
                onClick={() => setMode(tab.id)}
              >
                {tab.label}
              </Button>
            ))}
          </div>

          <div className="fs-rename-fields">
            {mode === 'replace' && (
              <div>
                <label>
                  Find:
                  <Input
                    variant="input"
                    type="text"
                    value={findText}
                    onChange={(e) => setFindText(e.target.value)}
                    placeholder="e.g. old_text"
                  />
                </label>
                <label>
                  Replace with:
                  <Input
                    variant="input"
                    type="text"
                    value={replaceText}
                    onChange={(e) => setReplaceText(e.target.value)}
                    placeholder="e.g. new_text"
                  />
                </label>
                <div className="fs-modal-line">
                  <label>
                    <Checkbox checked={useRegex} onChange={(e) => setUseRegex(e.target.checked)} />
                    Use regular expressions
                  </label>
                  <label>
                    <Checkbox checked={caseSensitive} onChange={(e) => setCaseSensitive(e.target.checked)} />
                    Case sensitive
                  </label>
                </div>
              </div>
            )}

            {mode === 'prefix_suffix' && (
              <div>
                <label>
                  Prefix
                  <Input
                    variant="input"
                    type="text"
                    value={prefix}
                    onChange={(e) => setPrefix(e.target.value)}
                    placeholder="e.g. v1_"
                  />
                </label>
                <label>
                  Suffix before extension
                  <Input
                    variant="input"
                    type="text"
                    value={suffix}
                    onChange={(e) => setSuffix(e.target.value)}
                    placeholder="e.g. _backup"
                  />
                </label>
              </div>
            )}

            {mode === 'numbering' && (
              <div>
                <label>
                  Base prefix
                  <Input
                    variant="input"
                    type="text"
                    value={numberBase}
                    onChange={(e) => setNumberBase(e.target.value)}
                    placeholder="e.g. photo_"
                  />
                </label>
                <label>
                  Start number
                  <Input
                    variant="input"
                    type="number"
                    value={startNumber}
                    onChange={(e) => setStartNumber(Math.max(0, parseInt(e.target.value, 10) || 0))}
                  />
                </label>
                <label>
                  Zero padding
                  <Input
                    variant="input"
                    type="number"
                    min="1"
                    max="6"
                    value={padDigits}
                    onChange={(e) => setPadDigits(Math.min(6, Math.max(1, parseInt(e.target.value, 10) || 1)))}
                  />
                </label>
              </div>
            )}

            {mode === 'case' && (
              <div>
                {[
                  { id: 'lowercase', label: 'lowercase.ext' },
                  { id: 'uppercase', label: 'UPPERCASE.EXT' },
                  { id: 'title', label: 'Title Case.ext' },
                  { id: 'kebab', label: 'kebab-case.ext' },
                  { id: 'snake', label: 'snake_case.ext' },
                ].map((c) => (
                  <label key={c.id}>
                    <Radio
                      name="caseType"
                      checked={caseType === c.id}
                      onChange={() => setCaseType(c.id)}
                    />
                    {c.label}
                  </label>
                ))}
              </div>
            )}

            {mode === 'extension' && (
              <div>
                <label>
                  New extension
                  <Input
                    variant="input"
                    type="text"
                    value={newExtension}
                    onChange={(e) => setNewExtension(e.target.value)}
                    placeholder="e.g. .png or .txt"
                  />
                </label>
              </div>
            )}
          </div>

          {/* Live Preview Table */}
          <div className="fs-rename-preview">
            <table>
              <thead>
                <tr>
                  <th>Original name</th>
                  <th>New name</th>
                </tr>
              </thead>
              <tbody>
                {previewItems.map((item, idx) => (
                  <tr key={idx} className={item.changed ? 'fs-renamed' : undefined}>
                    <td>{item.original}</td>
                    <td>
                      {item.newName}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>

          {!errorMessage && (badPattern || nameUsedTwice) && (
            <div role="alert">
              {badPattern || `Two files would be called "${nameUsedTwice}".`}
            </div>
          )}

          {errorMessage && (
            <div role="alert">
              <span>{errorMessage}</span>
            </div>
          )}

          {isExecuting && (
            <div>
              <span>Renaming files... {progress}%</span>
              <progress aria-label="Rename progress" max="100" value={progress} />
            </div>
          )}

        </div>

        <div className="fs-modal-footer">
          <Button variant="chrome" onClick={onClose} disabled={isExecuting}>
            Cancel
          </Button>
          <Button
            variant="chrome" active
            onClick={handleExecute}
            disabled={isExecuting || stopped || Boolean(nameUsedTwice) || !changed}
          >
            {isExecuting ? 'Renaming...' : `Rename ${changed} ${changed === 1 ? 'file' : 'files'}`}
          </Button>
        </div>
      </ModalPanel>
    </ModalOverlay>
  );

  return typeof document !== 'undefined' ? createPortal(content, document.body) : content;
}
