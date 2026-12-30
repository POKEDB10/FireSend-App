import React, { useState, useEffect, useCallback, useMemo, useRef } from 'react';
import { createPortal } from 'react-dom';
import { createAppClient } from '../client/appClient.js';
import AppIcon from './AppIcon.jsx';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Radio } from './ui/Checkbox.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';

// Theme variables, so the dialog follows the active theme (it used fixed Catppuccin colours and a monospace font).
export default function ImportSshConfigModal({
  isOpen = false,
  onClose,
  onImportSuccess,
}) {
  const client = useMemo(() => createAppClient(), []);

  const [configPath, setConfigPath] = useState('~/.ssh/config');
  const [scanning, setScanning] = useState(false);
  const [scanResult, setScanResult] = useState(null);
  const [scanError, setScanError] = useState(null);

  const [selectedAliases, setSelectedAliases] = useState(new Set());
  const [strategy, setStrategy] = useState('skipExisting');
  const [importing, setImporting] = useState(false);
  const [importReport, setImportReport] = useState(null);
  const [showWarnings, setShowWarnings] = useState(true);

  // The list always belongs to the file in the field: another path empties it, and a late answer is not used.
  const pathRef = useRef(configPath);
  const changePath = (value) => {
    pathRef.current = value;
    setConfigPath(value);
    setScanResult(null);
    setSelectedAliases(new Set());
  };

  // Scan function
  const handleScan = useCallback(async (pathOverride) => {
    const targetPath = String(pathOverride ?? '').trim();
    setScanning(true);
    setScanError(null);
    setScanResult(null);
    setSelectedAliases(new Set());
    setImportReport(null);
    try {
      const res = await client.presets.sshConfigScan(targetPath || undefined);
      if (pathRef.current.trim() !== targetPath) return;
      setScanResult(res);
      // Auto-select candidates that don't already exist
      const initial = new Set();
      if (res?.entries) {
        for (const entry of res.entries) {
          if (!entry.alreadyExists) {
            initial.add(entry.alias);
          }
        }
      }
      setSelectedAliases(initial);
    } catch (err) {
      setScanError(`Could not scan the file. Check the path and try again. ${err?.message || err}`);
    } finally {
      setScanning(false);
    }
  }, [client]);

  // Initial scan on modal open
  useEffect(() => {
    if (isOpen) {
      setScanResult(null);
      setScanError(null);
      setImportReport(null);
      handleScan(pathRef.current);
    }
  }, [isOpen, handleScan]);

  const toggleSelect = (alias) => {
    setSelectedAliases((prev) => {
      const next = new Set(prev);
      if (next.has(alias)) {
        next.delete(alias);
      } else {
        next.add(alias);
      }
      return next;
    });
  };

  const selectAll = () => {
    if (!scanResult?.entries) return;
    const all = new Set(scanResult.entries.map((e) => e.alias));
    setSelectedAliases(all);
  };

  const deselectAll = () => {
    setSelectedAliases(new Set());
  };

  const handleImport = async () => {
    if (!scanResult?.entries || selectedAliases.size === 0) return;
    const toImport = scanResult.entries
      .filter((e) => selectedAliases.has(e.alias))
      .map((e) => ({
        alias: e.alias,
        hostName: e.hostName,
        user: e.user || null,
        port: e.port,
        identityFile: e.identityFile || null,
        proxyJump: e.proxyJump || null,
      }));

    setImporting(true);
    setScanError(null);
    try {
      const report = await client.presets.sshConfigImport(toImport, strategy);
      setImportReport(report);
      if (onImportSuccess) {
        onImportSuccess();
      }
    } catch (err) {
      setScanError(`Nothing was imported. ${err?.message || err}`);
    } finally {
      setImporting(false);
    }
  };

  const panelRef = useRef(null);
  useModalFocus(panelRef, { open: isOpen, onEscape: () => { if (!importing) onClose(); } });

  if (!isOpen) return null;

  const entries = scanResult?.entries || [];
  const globalWarnings = scanResult?.global_warnings || scanResult?.globalWarnings || [];
  const hasWarnings = globalWarnings.length > 0 || entries.some((e) => e.warnings && e.warnings.length > 0);

  const modalContent = (
    <ModalOverlay
      variant="overlay"
      className="modal-backdrop"
      onClick={(e) => {
        if (e.target === e.currentTarget && !importing) onClose();
      }}
    >
      <ModalPanel
        variant="card" size="lg"
        ref={panelRef} role="dialog" aria-modal="true" aria-labelledby="fs-import-ssh-title"
      >
        <div className="fs-modal-header">
          <h3 id="fs-import-ssh-title">Import SSH config</h3>
          <IconButton variant="icon" aria-label="Close" title="Close" onClick={onClose} disabled={importing}>
            <AppIcon name="close" size={14} />
          </IconButton>
        </div>
        <div className="fs-modal-body">
          <div className="fs-input-with-button">
            <Input variant="input" aria-label="SSH config path"
              type="text"
              value={configPath}
              onChange={(e) => changePath(e.target.value)}
              placeholder="~/.ssh/config"
            />
            <Button variant="chrome"
              onClick={() => handleScan(configPath)}
              disabled={scanning}
            >
              {scanning ? 'Scanning...' : 'Scan file'}
            </Button>
          </div>

          {/* Error Message */}
          {scanError && (
            <div role="alert">
              {scanError}
            </div>
          )}

          {/* Import Report Banner */}
          {importReport && (
            <div>
              <span>
                Processed: {importReport.imported_count || importReport.importedCount || 0} imported,{' '}
                {importReport.overwritten_count || importReport.overwrittenCount || 0} overwritten,{' '}
                {importReport.skipped_count || importReport.skippedCount || 0} skipped.
              </span>
            </div>
          )}

          {importReport?.errors?.length > 0 && (
            <div role="alert" className="fs-danger">
              {importReport.errors.map((line) => <div key={line}>{line}</div>)}
            </div>
          )}

          {/* Warnings Section / Accordion */}
          {hasWarnings && (
            <div>
              <Button variant="chrome" aria-expanded={showWarnings} onClick={() => setShowWarnings(!showWarnings)}>
                {showWarnings ? 'Hide' : 'Show'} warnings ({globalWarnings.length + entries.flatMap((e) => e.warnings || []).length})
              </Button>
              {showWarnings && (
                <div>
                  {globalWarnings.map((w, idx) => (
                    <div key={idx}>{w}</div>
                  ))}
                  {entries.flatMap((e) => (e.warnings || []).map((w, wIdx) => (
                    <div key={`${e.alias}-${wIdx}`}>[{e.alias}] {w}</div>
                  )))}
                </div>
              )}
            </div>
          )}

          {/* Candidates Header & Select Controls */}
          {scanResult && (
            <div className="fs-modal-line">
              <div>
                Found {entries.length} {entries.length === 1 ? 'host' : 'hosts'} in config
              </div>
              {entries.length > 0 && (
                <div>
                  <Button variant="chrome"
                    onClick={selectAll}
                  >
                    Select all
                  </Button>
                  <Button variant="chrome"
                    onClick={deselectAll}
                  >
                    Deselect all
                  </Button>
                </div>
              )}
            </div>
          )}

          {/* Candidate List */}
          {scanResult && entries.length === 0 && (
            <div>
              No hosts found. Check the file path and scan again.
            </div>
          )}

          {entries.length > 0 && (
            <div>
              {entries.map((item) => {
                const isSelected = selectedAliases.has(item.alias);
                const hasJump = item.hasProxyJump || !!item.proxyJump;
                const alreadyExists = item.alreadyExists;

                return (
                  <div className="fs-import-row" key={item.alias}>
                    <input
                      type="checkbox"
                      aria-label={item.alias} checked={isSelected}
                      onChange={() => toggleSelect(item.alias)}
                    />
                    <div>
                      <div className="fs-modal-line">
                        <strong>
                          {item.alias}
                        </strong>
                        {alreadyExists && (
                          <span
                            title={item.existsReason || 'Profile already exists in database'}
                          >
                            Already exists
                          </span>
                        )}
                        {hasJump && (
                          <span
                            title={`Connects through ${item.proxyJump}`}
                          >
                            ProxyJump: {item.proxyJump}
                          </span>
                        )}
                        {item.identityFile && (
                          <span
                            title={`IdentityFile: ${item.identityFile}`}
                          >
                            Key
                          </span>
                        )}
                      </div>
                      <div>
                        {item.user ? `${item.user}@` : ''}{item.hostName}:{item.port}
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>
          )}

          {/* Import Strategy Options */}
          {entries.length > 0 && (
            <div>
              <div>
                If the profile already exists
              </div>
              <div className="fs-modal-line">
                <label>
                  <Radio
                    name="strategy"
                    value="skipExisting"
                    checked={strategy === 'skipExisting'}
                    onChange={() => setStrategy('skipExisting')}
                  />
                  <span>Skip existing</span>
                </label>
                <label>
                  <Radio
                    name="strategy"
                    value="overwrite"
                    checked={strategy === 'overwrite'}
                    onChange={() => setStrategy('overwrite')}
                  />
                  <span>Overwrite</span>
                </label>
                <label>
                  <Radio
                    name="strategy"
                    value="renameNew"
                    checked={strategy === 'renameNew'}
                    onChange={() => setStrategy('renameNew')}
                  />
                  <span>Rename new</span>
                </label>
              </div>
            </div>
          )}
        </div>

        <div className="fs-modal-footer">
          {!importReport && <Button variant="chrome"
            onClick={onClose}
            disabled={importing}
          >
            Cancel
          </Button>}
          <Button
            variant="chrome" active={!importReport} onClick={handleImport}
            disabled={importing || selectedAliases.size === 0}
          >
            {importing ? 'Importing...' : `Import ${selectedAliases.size} ${selectedAliases.size === 1 ? 'host' : 'hosts'}`}
          </Button>
          {importReport && <Button variant="chrome" active onClick={onClose} disabled={importing}>Done</Button>}
        </div>
      </ModalPanel>
    </ModalOverlay>
  );

  return typeof document !== 'undefined' ? createPortal(modalContent, document.body) : modalContent;
}
