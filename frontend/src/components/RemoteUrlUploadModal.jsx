import React, { useState, useEffect, useCallback, useRef } from 'react';
import { createPortal } from 'react-dom';
import AppIcon from './AppIcon.jsx';
import { createAppClient } from '../client/appClient.js';
import { Button, IconButton } from './ui/Button.jsx';
import { Input } from './ui/Input.jsx';
import { Radio } from './ui/Checkbox.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { useModalFocus } from '../hooks/useModalFocus.js';
import { formatSize } from '../utils/displayFormat.js';

// With http or https in it: a password typed for the encrypted address must not go over the open one.
// Without either it is https; anything else has no site.
const siteOf = (address) => {
  for (const full of [address.trim(), `https://${address.trim()}`]) {
    try {
      const { protocol, origin } = new URL(full);
      if (/^https?:$/.test(protocol)) return origin;
    } catch { /* The next form. */ }
  }
  return '';
};

export default function RemoteUrlUploadModal({
  sftp = true,
  open = false,
  isOpen = false,
  onClose,
  remoteDir = '/',
  profileId = null,
  onUploadEnqueued,
  onEnqueueSuccess,
}) {
  const isModalOpen = open || isOpen;
  const notifySuccess = onUploadEnqueued || onEnqueueSuccess;
  const [url, setUrl] = useState('');
  const [customFilename, setCustomFilename] = useState('');
  const [probing, setProbing] = useState(false);
  const [probeResult, setProbeResult] = useState(null);
  const [probeError, setProbeError] = useState(null);
  const [preferExec, setPreferExec] = useState(true);
  const [httpUsername, setHttpUsername] = useState('');
  const [httpPassword, setHttpPassword] = useState('');
  const [showAuth, setShowAuth] = useState(false);
  const [enqueuing, setEnqueuing] = useState(false);
  const [actionError, setActionError] = useState(null);

  // The website the sign-in was typed for. The fields take nothing before there is one.
  const signInFor = useRef('');
  // Going into either field with another website's sign-in still in them empties both.
  const startSignIn = () => {
    const site = siteOf(url);
    if (signInFor.current !== site) {
      setHttpUsername('');
      setHttpPassword('');
    }
    signInFor.current = site;
  };
  const changeSignIn = (set) => (e) => {
    startSignIn();
    set(e.target.value);
  };

  const client = React.useMemo(() => createAppClient(), []);

  // The answer for an address that was changed meanwhile is not used.
  const probedRef = useRef('');

  const handleProbeUrl = useCallback(async (urlToProbe) => {
    const targetUrl = (urlToProbe || url || '').trim();
    if (!targetUrl) return;
    probedRef.current = targetUrl;
    setProbing(true);
    setProbeError(null);
    try {
      const res = await client.transfer.probeRemoteUrl(targetUrl);
      if (res && probedRef.current === targetUrl) {
        setProbeResult(res);
        // Not over a name that was typed while the website was asked.
        if (res.filename) setCustomFilename((name) => name || res.filename);
      }
    } catch (err) {
      if (probedRef.current === targetUrl) setProbeError(String(err?.message || err));
    } finally {
      if (probedRef.current === targetUrl) setProbing(false);
    }
  }, [url, client]);

  // Another address: what was found out about the last one, its file name included, does not apply to it.
  const changeUrl = (value) => {
    setUrl(value);
    probedRef.current = '';
    setProbing(false);
    setProbeResult(null);
    setProbeError(null);
    if (customFilename && customFilename === probeResult?.filename) setCustomFilename('');
  };

  // Reset form state when opened
  useEffect(() => {
    if (isModalOpen) {
      setUrl('');
      setCustomFilename('');
      probedRef.current = '';
      setProbing(false);
      setProbeResult(null);
      setProbeError(null);
      setActionError(null);
      // The next address may be another site: it must not get this sign-in.
      setHttpUsername('');
      setHttpPassword('');
      signInFor.current = '';
      setShowAuth(false);
      setEnqueuing(false);
    }
  }, [isModalOpen]);

  const handlePasteClipboard = async () => {
    try {
      if (typeof navigator !== 'undefined' && navigator.clipboard?.readText) {
        const text = await navigator.clipboard.readText();
        const trimmed = text?.trim() || '';
        if (trimmed) {
          changeUrl(trimmed);
          handleProbeUrl(trimmed);
        }
      }
    } catch {
      // Ignored if user declines or clipboard is empty
    }
  };

  const handleStartUpload = async (e) => {
    e?.preventDefault();
    const cleanUrl = url.trim();
    if (!cleanUrl) {
      setActionError('Please enter a valid remote URL.');
      return;
    }

    if ((httpUsername || httpPassword) && signInFor.current !== siteOf(cleanUrl)) {
      setHttpUsername('');
      setHttpPassword('');
      setShowAuth(true);
      setActionError(`The sign-in was for ${signInFor.current}. Type the one for ${siteOf(cleanUrl) || 'this address'}, or upload without one.`);
      return;
    }

    setEnqueuing(true);
    setActionError(null);

    try {
      const res = await client.transfer.enqueueRemoteUrl(cleanUrl, remoteDir, {
        filename: customFilename.trim() || undefined,
        preferServerExec: sftp && preferExec,
        profileId,
        httpAuthUsername: httpUsername.trim() || undefined,
        // As typed: spaces can be part of a password or token.
        httpAuthPassword: httpPassword || undefined,
      });

      if (notifySuccess) {
        notifySuccess(res);
      }
      onClose();
    } catch (err) {
      setActionError(String(err?.message || err));
    } finally {
      setEnqueuing(false);
    }
  };

  const panelRef = useRef(null);
  useModalFocus(panelRef, { open: isModalOpen, onEscape: onClose });

  if (!isModalOpen) return null;

  const effectiveFilename = customFilename || probeResult?.filename || 'downloaded_file.bin';

  const content = (
    <ModalOverlay variant="overlay" onClick={onClose}>
      <ModalPanel
        variant="card" size="lg"
        ref={panelRef}
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-labelledby="remote-url-upload-title"
      >
        <div className="fs-modal-header">
          <h3 id="remote-url-upload-title">Upload from a web address</h3>
          <IconButton
            variant="icon"
            onClick={onClose}
            aria-label="Close"
          >
            <AppIcon name="close" size={14} />
          </IconButton>
        </div>

        <form onSubmit={handleStartUpload} className="fs-modal-form">
          <div className="fs-modal-body">
          {actionError && <div role="alert">{actionError}</div>}
          {probeError && <div className="fs-result-warn">The website did not answer the question for name and size: {probeError}. You can still start the upload.</div>}

          <div className="fs-form-group">
            <label htmlFor="remote-url-source">Web address</label>
            <div className="fs-input-with-button">
              <Input
                id="remote-url-source"
                type="text"
                required
                autoFocus
                placeholder="https://example.com/file.zip"
                variant="input"
                value={url}
                onChange={(e) => changeUrl(e.target.value)}
                onBlur={() => {
                  if (url.trim() && !probeResult && !probing) {
                    handleProbeUrl(url.trim());
                  }
                }}
              />
              <Button
                variant="chrome"
                onClick={handlePasteClipboard}
                title="Paste from clipboard"
              >
                Paste
              </Button>
              <Button
                variant="chrome"
                onClick={() => handleProbeUrl()}
                disabled={probing || !url.trim()}
                title="Ask the website for the file's name and size"
              >
                {probing ? 'Checking...' : 'Check'}
              </Button>
            </div>
          </div>

          {/* What the website answered */}
          {(probeResult || probing) && (
            <div className="fs-dim" role="status">
              {probing ? 'Asking the website for name and size...'
                : [effectiveFilename, probeResult?.totalSize ? formatSize(probeResult.totalSize) : 'size unknown', probeResult?.mimeType].filter(Boolean).join(', ')}
            </div>
          )}

          <div className="fs-form-group">
            <label>
              Name on the server
              <Input
                type="text"
                placeholder={effectiveFilename}
                variant="input"
                value={customFilename}
                onChange={(e) => setCustomFilename(e.target.value)}
              />
            </label>
            <span className="fs-form-hint">
              Saved as <code>{remoteDir.replace(/\/$/, '')}/{effectiveFilename}</code>
            </span>
          </div>

          {sftp && <div className="fs-form-group">
            {[
              [true, 'The server fetches the file', 'Usually fastest. Needs a server that allows commands and has curl or wget; otherwise the file comes through this PC.'],
              [false, 'Through this PC', 'This PC downloads the file and sends it on to the server. Nothing is saved on this PC.'],
            ].map(([exec, name, help]) => (
              <label key={name}>
                <Radio name="execStrategy" checked={preferExec === exec} onChange={() => setPreferExec(exec)} />
                <span>{name}<span className="fs-form-hint">{help}</span></span>
              </label>
            ))}
          </div>}

          <div className="fs-form-group">
            <Button
              variant="chrome" aria-expanded={showAuth}
              onClick={() => setShowAuth(!showAuth)}
            >
              {showAuth ? 'Hide sign-in' : 'Add sign-in'}
            </Button>

            {showAuth && (
              <div className="fs-modal-fields">
                <label>
                  User name
                  <Input
                    type="text"
                    variant="input"
                    disabled={!siteOf(url)}
                    placeholder={siteOf(url) ? undefined : 'Web address first'}
                    value={httpUsername}
                    onFocus={startSignIn}
                    onChange={changeSignIn(setHttpUsername)}
                  />
                </label>
                <label>
                  Password
                  <Input
                    type="password"
                    variant="input"
                    disabled={!siteOf(url)}
                    value={httpPassword}
                    onFocus={startSignIn}
                    onChange={changeSignIn(setHttpPassword)}
                  />
                </label>
                <p className="fs-form-hint">
                  With a sign-in the file always comes through this PC, so the server does not see the password. FireSend keeps the password only until it closes.
                </p>
              </div>
            )}
          </div>

          </div>
          <div className="fs-modal-footer">
            <Button
              variant="chrome"
              onClick={onClose}
              disabled={enqueuing}
            >
              Cancel
            </Button>
            <Button
              type="submit"
              variant="chrome" active
              disabled={enqueuing || !url.trim()}
            >
              {enqueuing ? 'Adding...' : 'Upload'}
            </Button>
          </div>
        </form>
      </ModalPanel>
    </ModalOverlay>
  );

  return typeof document !== 'undefined' ? createPortal(content, document.body) : content;
}
