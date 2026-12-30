import React, { useState, useEffect, useMemo, useRef } from 'react';
import { createPortal } from 'react-dom';
import AppIcon from './AppIcon.jsx';
import { createAppClient } from '../client/appClient.js';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Checkbox, Radio } from './ui/Checkbox.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';

const OCTAL_MODE = /^[0-7]{3,4}$/;

export default function PermissionsModal({
  isOpen = false,
  onClose,
  remotePath = '/',
  entryName = '',
  isDir = false,
  initialPermissions = null, // e.g. 0o755 or "0755"
  initialUid = null,
  initialGid = null,
  onPermissionsUpdated,
}) {
  const client = useMemo(() => createAppClient(), []);

  // Parse initial mode
  const parsedInitial = useMemo(() => {
    if (typeof initialPermissions === 'number') {
      return initialPermissions & 0o7777;
    }
    if (typeof initialPermissions === 'string') {
      const parsed = parseInt(initialPermissions, 8);
      if (!Number.isNaN(parsed)) return parsed & 0o7777;
    }
    return isDir ? 0o755 : 0o644;
  }, [initialPermissions, isDir]);

  // Checkbox states
  const [ownerRead, setOwnerRead] = useState(true);
  const [ownerWrite, setOwnerWrite] = useState(true);
  const [ownerExec, setOwnerExec] = useState(true);

  const [groupRead, setGroupRead] = useState(true);
  const [groupWrite, setGroupWrite] = useState(false);
  const [groupExec, setGroupExec] = useState(true);

  const [publicRead, setPublicRead] = useState(true);
  const [publicWrite, setPublicWrite] = useState(false);
  const [publicExec, setPublicExec] = useState(true);

  // Octal text input
  const [octalText, setOctalText] = useState('0755');

  // Ownership (UID/GID) states
  const [changeOwner, setChangeOwner] = useState(false);
  const [uidInput, setUidInput] = useState(initialUid != null ? String(initialUid) : '');
  const [gidInput, setGidInput] = useState(initialGid != null ? String(initialGid) : '');

  // Timestamps (touch)
  const [touchAction, setTouchAction] = useState('keep'); // 'keep', 'now'

  // Recursive options
  const [recursive, setRecursive] = useState(false);
  const [applyScope, setApplyScope] = useState('all'); // 'all', 'files_only', 'dirs_only'

  // Execution state
  // setuid / setgid / sticky (the leading octal digit); kept so Apply does not clear them.
  const [specialBits, setSpecialBits] = useState(0);
  const [saving, setSaving] = useState(false);
  const [errorMessage, setErrorMessage] = useState(null);

  // Sync from numeric mode to checkboxes and text
  const applyNumericMode = (mode) => {
    const oR = (mode & 0o400) !== 0;
    const oW = (mode & 0o200) !== 0;
    const oX = (mode & 0o100) !== 0;

    const gR = (mode & 0o040) !== 0;
    const gW = (mode & 0o020) !== 0;
    const gX = (mode & 0o010) !== 0;

    const pR = (mode & 0o004) !== 0;
    const pW = (mode & 0o002) !== 0;
    const pX = (mode & 0o001) !== 0;

    setOwnerRead(oR);
    setOwnerWrite(oW);
    setOwnerExec(oX);

    setGroupRead(gR);
    setGroupWrite(gW);
    setGroupExec(gX);

    setPublicRead(pR);
    setPublicWrite(pW);
    setPublicExec(pX);

    setSpecialBits(mode & 0o7000);
    setOctalText(`${((mode >> 9) & 7)}${((mode >> 6) & 7)}${((mode >> 3) & 7)}${(mode & 7)}`);
  };

  useEffect(() => {
    if (isOpen) {
      applyNumericMode(parsedInitial);
      setUidInput(initialUid != null ? String(initialUid) : '');
      setGidInput(initialGid != null ? String(initialGid) : '');
      setChangeOwner(false);
      setTouchAction('keep');
      setRecursive(false);
      setApplyScope('all');
      setErrorMessage(null);
      setSaving(false);
    }
  }, [isOpen, parsedInitial, initialUid, initialGid]);

  // Recalculate octal text whenever checkboxes change
  const currentMode = useMemo(() => {
    let mode = specialBits;
    if (ownerRead) mode |= 0o400;
    if (ownerWrite) mode |= 0o200;
    if (ownerExec) mode |= 0o100;

    if (groupRead) mode |= 0o040;
    if (groupWrite) mode |= 0o020;
    if (groupExec) mode |= 0o010;

    if (publicRead) mode |= 0o004;
    if (publicWrite) mode |= 0o002;
    if (publicExec) mode |= 0o001;

    return mode;
  }, [ownerRead, ownerWrite, ownerExec, groupRead, groupWrite, groupExec, publicRead, publicWrite, publicExec, specialBits]);

  // Each matrix box flips one bit and keeps the numeric field in step with the boxes.
  const setBit = (bit, on) => applyNumericMode(on ? currentMode | bit : currentMode & ~bit);

  const handleOctalChange = (text) => {
    if (OCTAL_MODE.test(text.trim())) applyNumericMode(parseInt(text, 8));
    setOctalText(text);
  };
  // The boxes still show the old mode while a number is half typed; applying that would look like it worked.
  const octalValid = OCTAL_MODE.test(octalText.trim());

  // A new owner or time for everything in a folder leaves the permissions of its files alone, unless they were changed
  // too; so does one for an item whose permissions the server did not tell.
  const otherChange = touchAction === 'now' || (changeOwner && (uidInput.trim() !== '' || gidInput.trim() !== ''));
  const keepMode = otherChange && currentMode === parsedInitial && ((isDir && recursive) || initialPermissions == null);

  const handleSave = async () => {
    setSaving(true);
    setErrorMessage(null);

    const nowSecs = Math.floor(Date.now() / 1000);
    const mtime = touchAction === 'now' ? nowSecs : null;
    const atime = touchAction === 'now' ? nowSecs : null;
    const uid = changeOwner && uidInput.trim() !== '' ? Number(uidInput.trim()) : null;
    const gid = changeOwner && gidInput.trim() !== '' ? Number(gidInput.trim()) : null;

    try {
      await client.remote.setPermissions(remotePath, {
        // Recursive: only the rwx bits are sent; the backend keeps each item's own setuid / setgid / sticky bits.
        mode: keepMode ? null : isDir && recursive ? currentMode & 0o777 : currentMode,
        uid,
        gid,
        mtime,
        atime,
        recursive: isDir && recursive,
        applyToSubdirs: applyScope === 'all' || applyScope === 'dirs_only',
        applyToFiles: applyScope === 'all' || applyScope === 'files_only',
      });
      onPermissionsUpdated?.();
      onClose();
    } catch (err) {
      const msg = String(err?.message || err);
      if (
        (uid != null || gid != null) &&
        (msg.toLowerCase().includes('permission denied') ||
          msg.toLowerCase().includes('eperm') ||
          msg.toLowerCase().includes('code: 3') ||
          msg.toLowerCase().includes('operation not permitted'))
      ) {
        setErrorMessage(
          `The server refused to change the owner or the group. The files must be yours and you must belong to the new group; only an administrator can give files to another owner. ${msg}`
        );
      } else {
        setErrorMessage(msg);
      }
    } finally {
      setSaving(false);
    }
  };

  const panelRef = useRef(null);
  useModalFocus(panelRef, { open: isOpen, onEscape: onClose });

  if (!isOpen) return null;

  const content = (
    <ModalOverlay variant="overlay" onClick={onClose}>
      <ModalPanel
        variant="card"
        ref={panelRef} role="dialog" aria-modal="true" aria-label="Permissions and owner"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="fs-modal-header">
          <h3 className="fs-modal-title">Permissions and owner</h3>
          <IconButton variant="icon" onClick={onClose} aria-label="Close" title="Close" disabled={saving}>
            <AppIcon name="close" size={14} />
          </IconButton>
        </div>

        <div className="fs-modal-body">
        <code title={remotePath}>{entryName || remotePath}</code>
        <table className="fs-permissions">
          <thead>
            <tr><th>Who</th><th>Read</th><th>Write</th><th>Execute</th></tr>
          </thead>
          <tbody>
            {['Owner', 'Group', 'Others'].map((role, row) => (
              <tr key={role}>
                <th scope="row">{role}</th>
                {['Read', 'Write', 'Execute'].map((label, column) => {
                  const bit = 0o400 >> (row * 3 + column);
                  return (
                    <td key={label}>
                      <Checkbox aria-label={`${role} ${label.toLowerCase()}`} checked={Boolean(currentMode & bit)}
                        onChange={(e) => setBit(bit, e.target.checked)} />
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
        <div className="fs-modal-line">
          <label>Number (755)
            <Input variant="input" type="text" inputMode="numeric" value={octalText}
              onChange={(e) => handleOctalChange(e.target.value)}
              aria-label="Numeric permissions" aria-invalid={!octalValid} />
          </label>
          <div className="fs-modal-line">
            {[
              { label: '755 (Dir)', mode: 0o755 },
              { label: '644 (File)', mode: 0o644 },
              { label: '777 (Full)', mode: 0o777 },
              { label: '600 (Key)', mode: 0o600 },
            ].map((preset) => (
              <Button
                variant="chrome" key={preset.label}
                onClick={() => applyNumericMode((currentMode & 0o7000) | preset.mode)}
              >
                {preset.label}
              </Button>
            ))}
          </div>
        </div>

        {!octalValid && <div role="alert">Enter 3 or 4 digits from 0 to 7, for example 755.</div>}
        <div className="fs-modal-section">
          <label>
            <Checkbox
              checked={changeOwner}
              onChange={(e) => setChangeOwner(e.target.checked)}
            />
            Change owner or group
          </label>

          {changeOwner && (
            <div className="fs-modal-fields">
              <label>
                Owner (UID)
                <Input
                  variant="input"
                  type="number"
                  value={uidInput}
                  onChange={(e) => setUidInput(e.target.value)}
                  placeholder="e.g. 1000"
                />
              </label>
              <label>
                Group (GID)
                <Input
                  variant="input"
                  type="number"
                  value={gidInput}
                  onChange={(e) => setGidInput(e.target.value)}
                  placeholder="e.g. 1000"
                />
              </label>
              <p className="fs-form-hint">Most servers require root access to change the owner. Choose a group you belong to.</p>
            </div>
          )}
        </div>

        <div className="fs-modal-line">
          <span>File times</span>
          <div className="fs-modal-line">
            <label>
              <Radio
                name="touchAction"
                checked={touchAction === 'keep'}
                onChange={() => setTouchAction('keep')}
              />
              Keep existing
            </label>
            <label>
              <Radio
                name="touchAction"
                checked={touchAction === 'now'}
                onChange={() => setTouchAction('now')}
              />
              Set to now
            </label>
          </div>
        </div>

        {/* Recursive application (if directory) */}
        {isDir && (
          <div>
            <label>
              <Checkbox
                checked={recursive}
                onChange={(e) => setRecursive(e.target.checked)}
              />
              Apply to everything inside
            </label>

            {recursive && (
              <div className="fs-modal-line">
                <label>
                  <Radio
                    name="applyScope"
                    checked={applyScope === 'all'}
                    onChange={() => setApplyScope('all')}
                  />
                  Apply to all files and directories
                </label>
                <label>
                  <Radio
                    name="applyScope"
                    checked={applyScope === 'files_only'}
                    onChange={() => setApplyScope('files_only')}
                  />
                  Apply to files only
                </label>
                <label>
                  <Radio
                    name="applyScope"
                    checked={applyScope === 'dirs_only'}
                    onChange={() => setApplyScope('dirs_only')}
                  />
                  Apply to directories only
                </label>
              </div>
            )}
            {recursive && keepMode && (
              <div className="fs-form-hint">
                Every item keeps its own permissions. Only the owner or time changes.
              </div>
            )}
            {recursive && !keepMode && specialBits !== 0 && (
              <div className="fs-form-hint">
                Recursive apply changes only the rwx bits: every item, this one included, keeps its own setuid, setgid and sticky bits.
              </div>
            )}
          </div>
        )}

        {errorMessage && (
          <div role="alert">
            <span>{errorMessage}</span>
          </div>
        )}
        </div>

        <div className="fs-modal-footer">
          <Button variant="chrome" onClick={onClose} disabled={saving}>
            Cancel
          </Button>
          <Button
            variant="chrome" active
            onClick={handleSave}
            disabled={saving || !octalValid}
            title={octalValid ? undefined : 'The number needs 3 or 4 digits from 0 to 7, for example 755.'}
          >
            {saving ? 'Applying...' : 'Apply changes'}
          </Button>
        </div>
      </ModalPanel>
    </ModalOverlay>
  );

  return typeof document !== 'undefined' ? createPortal(content, document.body) : content;
}
