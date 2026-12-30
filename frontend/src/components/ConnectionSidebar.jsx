import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useDialogs } from '../dialogs/DialogProvider.jsx';
import { useConnectionState } from '../hooks/useConnectionState.js';
import { useModalFocus } from '../hooks/useModalFocus.js';
import { isSftp, serverType } from '../utils/serverType.js';
import { parseConnectionTarget } from '../utils/connectionTarget.js';
import AppIcon from './AppIcon.jsx';
import FireSendLogo from './FireSendLogo.jsx';
import { askToTrustKey, plainHost } from '../dialogs/askToTrustKey.jsx';
import ProfilePicker from './ProfilePicker.jsx';
import ImportSshConfigModal from './ImportSshConfigModal.jsx';
import { Button, IconButton } from './ui/Button.jsx';
import { ModalOverlay, ModalPanel } from './ui/Modal.jsx';
import { Input, Select, Textarea } from './ui/Input.jsx';
import { Checkbox } from './ui/Checkbox.jsx';

const DISCONNECTED_HINT_STORAGE_KEY = 'firesend.hideDisconnectedHint.v1';

function normalizeConflictPolicy(value) {
  const normalized = String(value || '').trim().toLowerCase();
  return ['overwrite', 'rename', 'skip'].includes(normalized) ? normalized : '';
}

function sanitizeSecretValue(value) {
  if (typeof value !== 'string') return '';
  // SECURITY: Strip NUL bytes from keychain-loaded secrets before reflecting them into React state.
  return value.split('\0').join('');
}

function defaultForm() {
  return {
    presetId: '',
    protocol: 'sftp',
    name: '',
    host: '',
    port: '22',
    username: '',
    authMethod: 'password',
    password: '',
    privateKey: '',
    passphrase: '',
    remotePath: '/',
    fingerprint: '',
    allowRemoteExec: true,
    uploadConflictPolicy: '',
    downloadConflictPolicy: '',
    // null = follow the app-wide SHA-256 setting; a saved false would switch the check off for this server.
    integrityVerifySha256: null,
    compression: false,
    proxyJump: '',
    identityFile: '',
  };
}

// The saved sign-in of a server is not sent to another kind of server: an S3 secret would go out as a WebDAV password.
function passwordFor(form, protocol) {
  return form.presetId && serverType(protocol).family !== serverType(form.protocol).family ? '' : form.password;
}

function addressFields(form, parsed) {
  return {
    ...form,
    protocol: parsed.protocol,
    host: parsed.host,
    username: parsed.username || form.username,
    password: parsed.password || passwordFor(form, parsed.protocol),
    port: parsed.port ? String(parsed.port) : form.port,
    remotePath: parsed.remotePath || form.remotePath,
    authMethod: parsed.password && isSftp(parsed.protocol) ? 'password' : form.authMethod,
  };
}

function formConnection(input, saving = false) {
  const parsed = parseConnectionTarget(input.host, input.protocol);
  if (parsed.protocol === 'smb') throw new Error('SMB shares are not supported.');
  if (!parsed.isSupported || !parsed.host) throw new Error(parsed.warning || 'Enter a valid server address.');
  const form = addressFields(input, parsed);
  const ssh = isSftp(form.protocol);
  const profile = {
    id: form.presetId || undefined,
    protocol: form.protocol,
    name: form.name || form.host,
    host: form.host,
    port: Number(form.port) || serverType(form.protocol).port,
    username: saving ? form.username : form.username.trim(),
    ...(ssh ? { authMethod: form.authMethod } : { authKind: 'password' }),
    remotePath: form.remotePath || '/',
    allowRemoteExec: ssh && form.allowRemoteExec,
    transferSettings: {
      uploadConflictPolicy: normalizeConflictPolicy(form.uploadConflictPolicy) || null,
      downloadConflictPolicy: normalizeConflictPolicy(form.downloadConflictPolicy) || null,
      integrityVerifySha256: ssh ? form.integrityVerifySha256 ?? null : null,
    },
    compression: ssh && form.compression ? 'zlib@openssh.com' : null,
    proxyJump: ssh ? form.proxyJump.trim() : '',
    identityFile: ssh ? form.identityFile.trim() : '',
  };
  const secret = ssh ? {
    password: form.authMethod === 'password' ? form.password : undefined,
    privateKey: form.authMethod === 'key' ? form.privateKey : undefined,
    passphrase: form.passphrase || undefined,
  } : { password: form.password };
  return { profile, secret, fingerprint: ssh ? form.fingerprint || undefined : undefined };
}

export default function ConnectionSidebar({
  client,
  creds,
  activeCount = 0,
  relayCreds,
  profiles,
  selectedProfileId,
  onProfilesChange,
  onConnected,
  onRelayConnected,
  takeTurn,
  onRelayDisconnected,
  onDisconnected,
  onCollapse,
  onNeeded,
  onLog,
  inPane = false,
  openingName = '',
  view = 'workbench',
}) {
  const dialogs = useDialogs();
  const [form, setForm] = useState(defaultForm);
  const [relayPresetId, setRelayPresetId] = useState('');
  const [relayPassword, setRelayPassword] = useState('');
  const [relayPrivateKey, setRelayPrivateKey] = useState('');
  const [relayPassphrase, setRelayPassphrase] = useState('');
  const [relayBusy, setRelayBusy] = useState(false);
  const [showDetails, setShowDetails] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [error, setError] = useState('');
  const [notSavedNotice, setNotSavedNotice] = useState('');
  const [working, setBusy] = useState(false);
  const busy = working || !!openingName;
  const [reconnectOnStart, setReconnectOnStart] = useState(false);
  const [hostFeedback, setHostFeedback] = useState('');
  const [testResult, setTestResult] = useState(null); // { status:'pending'|'ok'|'error', logs:[], message:'' }
  const [showImportSshModal, setShowImportSshModal] = useState(false);
  const mountedRef = useRef(true);
  const presetRequestRef = useRef(0);
  const savingRef = useRef(false);
  const shownSelectionRef = useRef(null);
  const connectedProfileRef = useRef(null);
  connectedProfileRef.current = creds?.profileId;
  const [showDisconnectedHint, setShowDisconnectedHint] = useState(() => {
    if (typeof window === 'undefined') return true;
    try {
      return window.localStorage.getItem(DISCONNECTED_HINT_STORAGE_KEY) !== '1';
    } catch {
      return true;
    }
  });

  const activeProfile = useMemo(
    () => profiles.find((profile) => profile.id === creds?.profileId) || null,
    [creds?.profileId, profiles],
  );
  const activeSftp = isSftp(creds?.protocol ?? activeProfile?.protocol);
  const secondServer = profiles.find((profile) => profile.id === relayPresetId);
  const secondServerAuth = secondServer?.authMethod || secondServer?.authKind;
  const secondServerUsesKey = secondServerAuth === 'key' || !!secondServer?.privateKey;
  const showConnectionForm = !creds || showDetails;
  const { state, reason, reconnecting, reconnect } = useConnectionState(creds?.sessionId, client.connection, onLog);
  const isConnected = !!creds && state === 'connected';
  const needsTrust = state === 'needsTrust';
  let connectionLabel = openingName.trim() ? `Connecting to ${openingName}...` : 'Not connected';
  if (creds?.sessionId) {
    if (isConnected) connectionLabel = `Connected to ${creds.host}`;
    else if (reconnecting) connectionLabel = `Reconnecting to ${creds.host}...`;
    else if (needsTrust) connectionLabel = `${activeSftp ? 'Server key' : 'Certificate'} not trusted for ${creds.host}`;
    else {
      const message = !activeSftp && reason === 'Server key changed' ? 'Certificate changed' : reason;
      connectionLabel = `Disconnected from ${creds.host}${message ? `: ${message}` : ''}`;
    }
  }

  useEffect(() => {
    setShowDetails(false);
  }, [creds?.sessionId]);

  // The panel closes itself while all is well and comes back when there is something to do in it.
  const needed = !isConnected || !!notSavedNotice;
  useEffect(() => {
    if (!reconnecting) onNeeded?.(needed);
  }, [creds?.sessionId, needed, onNeeded, reconnecting]);

  // Also changed on the Settings page.
  useEffect(() => {
    if (view !== 'workbench') return;
    client.settings?.get?.().then((settings) => { if (mountedRef.current) setReconnectOnStart(!!settings?.reconnectOnStart); }, () => {});
  }, [client.settings, view]);
  const changeReconnectOnStart = (event) => {
    const { checked } = event.target;
    setReconnectOnStart(checked);
    client.settings.set({ reconnectOnStart: checked }).catch((rawError) => {
      setReconnectOnStart(!checked);
      setError(String(rawError?.message || rawError));
    });
  };

  useEffect(() => () => {
    // BUG FIX: Prevent setState calls after unmount in async connection/preset workflows.
    mountedRef.current = false;
  }, []);

  const applyPreset = useCallback(async (profileId) => {
    // The password is loaded first, so of two quick choices the slower one could fill the form last.
    const request = presetRequestRef.current + 1;
    presetRequestRef.current = request;
    const preset = profiles.find((profile) => profile.id === profileId);
    if (!preset) {
      setForm({
        ...defaultForm(),
        presetId: '',
      });
      setError('');
      setHostFeedback('');
      return undefined;
    }
    // Load persisted secret from keyring so user doesn't need to re-enter password
    let savedPassword = '';
    let savedPrivateKey = '';
    let savedPassphrase = '';
    let secretLoadError = '';
    try {
      const secret = await client.presets.loadSecret(preset.id);
      savedPassword = sanitizeSecretValue(secret?.password);
      savedPrivateKey = sanitizeSecretValue(secret?.privateKey);
      savedPassphrase = sanitizeSecretValue(secret?.passphrase);
    } catch (rawError) {
      if (rawError?.code === 'KEYRING_UNAVAILABLE' || rawError?.details?.requiresSecret) {
        secretLoadError = rawError?.message || 'Saved credentials are unavailable. Enter credentials to continue.';
      }
    }
    if (!mountedRef.current || request !== presetRequestRef.current) return undefined;
    const filled = {
      presetId: preset.id,
      protocol: serverType(preset.protocol).value,
      name: preset.name || '',
      host: preset.host || '',
      port: String(preset.port || serverType(preset.protocol).port),
      username: preset.username || '',
      authMethod: preset.authKind || 'password',
      password: savedPassword,
      privateKey: savedPrivateKey,
      passphrase: savedPassphrase,
      remotePath: preset.remotePath || preset.defaultRemotePath || '/',
      fingerprint: '',
      allowRemoteExec: !!preset.allowRemoteExec,
      uploadConflictPolicy: normalizeConflictPolicy(
        preset?.transferSettings?.uploadConflictPolicy
      ),
      downloadConflictPolicy: normalizeConflictPolicy(
        preset?.transferSettings?.downloadConflictPolicy
      ),
      integrityVerifySha256: preset?.transferSettings?.integrityVerifySha256 ?? null,
      compression: !!preset?.compression,
      proxyJump: preset.proxyJump || '',
      identityFile: preset.identityFile || '',
    };
    setForm(filled);
    setError(secretLoadError);
    setHostFeedback('');
    return filled;
  }, [client.presets, profiles]);

  useEffect(() => {
    if (selectedProfileId === undefined || selectedProfileId === null) return;
    // Once per choice: a refreshed list must not undo what is typed. A profile that is not (or no longer) there: blank.
    const shown = profiles.some((profile) => profile.id === selectedProfileId) ? selectedProfileId : '';
    if (shownSelectionRef.current === shown) return;
    shownSelectionRef.current = shown;
    applyPreset(shown);
    setShowDetails(shown !== connectedProfileRef.current);
  }, [selectedProfileId, applyPreset, profiles]);

  useEffect(() => {
    if (!creds || !activeProfile) return;
    applyPreset(activeProfile.id);
  }, [activeProfile, applyPreset, creds]);

  useEffect(() => {
    if (typeof window === 'undefined') return;
    try {
      window.localStorage.setItem(DISCONNECTED_HINT_STORAGE_KEY, showDisconnectedHint ? '0' : '1');
    } catch {
      // Ignore storage failures.
    }
  }, [showDisconnectedHint]);

  const updateField = (field, value) => {
    setForm((previous) => ({ ...previous, [field]: value }));
  };

  // The pasted key is used before the file, so choosing a file empties it.
  const setKeyFile = (path) => setForm((previous) => ({ ...previous, identityFile: path, privateKey: path ? '' : previous.privateKey }));
  const chooseKeyFile = async () => {
    try {
      const [path] = (await client.native.pickUploadFiles()) || [];
      if (path) setKeyFile(path);
    } catch (rawError) {
      setError(String(rawError?.message || rawError));
    }
  };

  const { family, port: defaultPort, encrypted } = serverType(form.protocol);
  const ssh = isSftp(form.protocol);
  const changeType = (protocol) => {
    setForm(previous => ({
      ...previous, protocol,
      password: passwordFor(previous, protocol),
      port: Number(previous.port) === defaultPort ? String(serverType(protocol).port) : previous.port,
    }));
    setHostFeedback('');
    setError('');
  };

  const parseHost = (value) => {
    const parsed = parseConnectionTarget(value, form.protocol);
    const smb = parsed.protocol === 'smb';
    setHostFeedback(smb ? 'SMB shares are not supported.' : parsed.feedback);
    if (parsed.isSupported && parsed.host && !smb) {
      setForm(previous => addressFields(previous, parsed));
    } else {
      updateField('host', value);
    }
  };

  // Connected all the same.
  const showConnectNotices = useCallback(({ secretNotSaved, hostKeyNotice }) => {
    if (hostKeyNotice?.message) onLog?.(hostKeyNotice.message, 'warn');
    if (!secretNotSaved) {
      setNotSavedNotice('');
      return;
    }
    const message = `Connected, but the password or key could not be saved on this computer (${secretNotSaved}). You will have to enter it again after a restart.`;
    setNotSavedNotice(message);
    onLog?.(message, 'warn');
  }, [onLog]);

  // With "More options" open, a message below the fields would appear out of sight.
  const errorRef = useRef(null);
  useEffect(() => {
    if (error) errorRef.current?.scrollIntoView?.({ block: 'nearest' });
  }, [error]);

  const testPanelRef = useRef(null);
  useModalFocus(testPanelRef, { open: Boolean(testResult), onEscape: () => setTestResult(null) });

  // Asks about a key that stopped a sign-in. `true`: trusted now, connect again. `null`: the error is about something else.
  const askAboutKey = useCallback(async (error, host) => {
    const trusted = await askToTrustKey({ client, dialogs, error, host });
    if (trusted !== null) onLog?.(`${trusted ? 'Trusted' : 'Did not trust'} the key of ${plainHost(error.details?.host || host)}`, trusted ? 'ok' : 'warn');
    return trusted;
  }, [client, dialogs, onLog]);

  // `newest`: whether no other server was chosen since the click.
  const testOrConnect = useCallback(async (mode = 'connect', asked = form, newest = mode === 'test' ? undefined : takeTurn?.()) => {
    setBusy(true);
    setError('');
    let again = false;
    try {
      const { profile, secret, fingerprint } = formConnection(asked);
      const { host, port, username, protocol } = profile;
      if (!username) {
        throw new Error(isSftp(protocol) ? 'SSH username is required.' : serverType(protocol).family === 's3' ? 'Access key is required.' : 'Username is required.');
      }

      if (mode === 'test' && !isSftp(protocol)) {
        setTestResult({ status: 'pending', logs: ['Testing connection...'] });
        await client.connection.test({ ...profile, ...secret });
        setTestResult({ status: 'ok', logs: ['Connection test succeeded.'] });
        onLog?.(`Connection test passed for ${host}:${port}`, 'ok');
        return;
      }
      if (mode === 'test') {
        setTestResult({ status: 'pending', logs: ['Probing SSH endpoint...'], message: '' });
        const probe = await client.connection.probe({
          ...profile,
          ...secret,
          hostFingerprint: fingerprint,
        });
        const probeLogs = [
          `Host reachable: ${probe?.reachable ? 'yes' : 'no'}`,
          `Latency: ${probe?.latencyMs ?? '-'} ms`,
          `Auth methods: ${Array.isArray(probe?.authMethods) && probe.authMethods.length ? probe.authMethods.join(', ') : '(unknown)'}`,
        ];
        if (probe?.banner) probeLogs.push(`Banner: ${String(probe.banner).slice(0, 140)}`);
        await client.connection.test({
          ...profile,
          ...secret,
          hostFingerprint: fingerprint,
        });
        setTestResult({
          status: 'ok',
          logs: [...probeLogs, 'Connection handshake successful.'],
          message: 'Connection test succeeded.',
        });
        onLog?.(`Connection test passed for ${host}:${port}`, 'ok');
        return;
      }

      const session = await client.connection.open({
        profile,
        secret,
        fingerprint,
      });
      // At once: another connection may be made while the list is read, and that one is the newer.
      onConnected?.({
        protocol,
        proxyJump: profile.proxyJump || '',
        sessionId: session.sessionId,
        host,
        port,
        username,
        server: session.server,
        profileId: session.profileId,
        remotePath: session.realPath || profile.remotePath,
        hostFingerprint: session.hostFingerprint,
        allowRemoteExec: profile.allowRemoteExec,
        desktop: true,
      });
      await onProfilesChange?.();
      if (!mountedRef.current) return;
      // SECURITY: Clear sensitive auth material from in-memory component state after successful connect.
      setForm((previous) => ({ ...previous, password: '', privateKey: '', passphrase: '' }));
      onLog?.(`Connected to ${host}:${port}`, 'ok');
      showConnectNotices(session);
    } catch (rawError) {
      if (!mountedRef.current) return;
      let nextError = String(rawError?.message || rawError || 'Connection failed');
      // Never fill in "Expected host key fingerprint" here: the next Connect would then pass as if the user had typed it.
      let trusted = null;
      try {
        if (serverType(asked.protocol).encrypted) trusted = await askAboutKey(rawError, asked.host);
      } catch (trustError) {
        nextError = String(trustError?.message || trustError);
      }
      if (!mountedRef.current) return;
      again = trusted === true;
      setTestResult((prev) => (
        prev && trusted === null
          ? { ...prev, status: 'error', logs: [...prev.logs, `Error: ${nextError}`], message: nextError }
          : null
      ));
      if (trusted === null) {
        setError(nextError);
        onLog?.(nextError, 'error');
      }
    } finally {
      if (mountedRef.current) {
        setBusy(false);
      }
    }
    if (again && newest?.() !== false) await testOrConnectRef.current(mode, asked, newest);
  }, [askAboutKey, client.connection, form, onConnected, onLog, onProfilesChange, showConnectNotices, takeTurn]);
  const testOrConnectRef = useRef(testOrConnect);
  useEffect(() => { testOrConnectRef.current = testOrConnect; });

  // The form may show another saved server by now, or a changed address.
  async function checkServerKey() {
    setShowDetails(true);
    const newest = takeTurn?.();
    const leadsThere = (to) => to.host === creds.host && Number(to.port) === Number(creds.port) && to.username === creds.username
      && (creds.proxyJump === undefined || (to.proxyJump || '').trim() === creds.proxyJump)
      && (!creds.protocol || serverType(to.protocol).value === serverType(creds.protocol).value);
    const asked = (form.presetId === creds.profileId && leadsThere(form)) || !activeProfile ? form : await applyPreset(activeProfile.id);
    if (asked && !leadsThere(asked)) {
      setError('The address of this server was changed. Press Connect to use the new one.');
      return false;
    }
    return asked && newest?.() !== false && testOrConnect('connect', asked, newest);
  }

  const connectRelayTarget = useCallback(async (asked = {
    preset: profiles.find((p) => p.id === relayPresetId), password: relayPassword, privateKey: relayPrivateKey, passphrase: relayPassphrase,
  }) => {
    if (!creds?.sessionId) return;
    const { preset } = asked;
    if (!preset || !isSftp(preset.protocol) || preset.id === creds.profileId) {
      setError('Pick a saved profile that is different from the active connection.');
      return;
    }
    setRelayBusy(true);
    setError('');
    let again = false;
    try {
      const host = preset.host;
      const port = Number(preset.port) || 22;
      const username = preset.username || '';
      if (!username) {
        throw new Error('The second server is missing a username.');
      }
      const authKind = preset.authKind || 'password';
      const profile = {
        id: preset.id,
        name: preset.name || host,
        host,
        port,
        username,
        authMethod: authKind === 'key' ? 'key' : 'password',
        remotePath: preset.remotePath || preset.defaultRemotePath || '/',
        allowRemoteExec: !!preset.allowRemoteExec,
        transferSettings: {
          uploadConflictPolicy: normalizeConflictPolicy(
            preset?.transferSettings?.uploadConflictPolicy
          ) || null,
          downloadConflictPolicy: normalizeConflictPolicy(
            preset?.transferSettings?.downloadConflictPolicy
          ) || null,
          integrityVerifySha256: preset?.transferSettings?.integrityVerifySha256 ?? null,
        },
      };
      const secret = {
        // Left empty: the saved one (an empty text would be tried as the password).
        password: (authKind === 'password' && asked.password) || undefined,
        privateKey: (authKind === 'key' && asked.privateKey) || undefined,
        passphrase: asked.passphrase || undefined,
      };
      const session = await client.connection.openSecondary({
        profile,
        secret,
        fingerprint: undefined,
      });
      await onProfilesChange?.();
      if (!mountedRef.current) return;
      onRelayConnected?.({
        sessionId: session.sessionId,
        host,
        port,
        username,
        server: session.server,
        profileId: session.profileId,
        remotePath: session.realPath || profile.remotePath,
        hostFingerprint: session.hostFingerprint,
        allowRemoteExec: profile.allowRemoteExec,
        desktop: true,
      });
      onLog?.(`Second server connected: ${username}@${host}:${port}`, 'ok');
      showConnectNotices(session);
      setRelayPassword('');
      setRelayPrivateKey('');
      setRelayPassphrase('');
    } catch (rawError) {
      let nextError = String(rawError?.message || rawError || 'Could not connect to the second server');
      let trusted = null;
      try {
        if (mountedRef.current) trusted = await askAboutKey(rawError, preset.host);
      } catch (trustError) {
        nextError = String(trustError?.message || trustError);
      }
      again = trusted === true;
      if (trusted === null) {
        if (mountedRef.current) setError(nextError);
        onLog?.(nextError, 'error');
      }
    } finally {
      if (mountedRef.current) {
        setRelayBusy(false);
      }
    }
    if (again) await connectRelayTargetRef.current(asked);
  }, [
    askAboutKey,
    client.connection,
    creds?.profileId,
    creds?.sessionId,
    onLog,
    onProfilesChange,
    onRelayConnected,
    profiles,
    relayPassphrase,
    relayPassword,
    relayPresetId,
    relayPrivateKey,
    showConnectNotices,
  ]);
  const connectRelayTargetRef = useRef(connectRelayTarget);
  useEffect(() => { connectRelayTargetRef.current = connectRelayTarget; });

  const disconnectRelayTarget = useCallback(async () => {
    setRelayBusy(true);
    try {
      await client.connection.closeSecondary();
      if (!mountedRef.current) return;
      onRelayDisconnected?.();
      onLog?.('Second server disconnected', 'ok');
    } catch (rawError) {
      onLog?.(String(rawError?.message || rawError || 'Could not disconnect the second server'), 'error');
    } finally {
      if (mountedRef.current) {
        setRelayBusy(false);
      }
    }
  }, [client.connection, onLog, onRelayDisconnected]);

  const handleSavePreset = useCallback(async () => {
    // A second click before the first answer would store a new connection twice.
    if (savingRef.current) return;
    savingRef.current = true;
    const shown = presetRequestRef.current;
    try {
      const { profile, secret } = formConnection(form, true);
      const saved = await client.presets.save(profile, secret);
      if (!mountedRef.current) return;
      // The form already shows what was saved (the list is still the old one here), unless another one was chosen meanwhile.
      if (shown === presetRequestRef.current) setForm((previous) => ({ ...previous, presetId: saved.id }));
      await onProfilesChange?.();
      onLog?.(`Saved profile ${saved.name}`, 'ok');
    } catch (rawError) {
      const nextError = String(rawError?.message || rawError || 'Failed to save profile');
      if (mountedRef.current) {
        setError(nextError);
      }
      onLog?.(nextError, 'error');
    } finally {
      savingRef.current = false;
    }
  }, [client.presets, form, onLog, onProfilesChange]);

  const handleDeletePreset = useCallback(async () => {
    if (!form.presetId) return;
    const name = profiles.find((p) => p.id === form.presetId)?.name || form.host;
    if (!await dialogs.confirm({
      title: 'Delete saved server',
      message: `Delete "${name}" and its saved password or key? No files are deleted.`,
      confirmLabel: 'Delete',
      cancelLabel: 'Cancel',
      tone: 'danger',
    })) return;
    const shown = presetRequestRef.current;
    try {
      await client.presets.delete(form.presetId);
      if (!mountedRef.current) return;
      if (shown === presetRequestRef.current) setForm(defaultForm());
      await onProfilesChange?.();
      onLog?.('Deleted saved profile', 'ok');
    } catch (rawError) {
      const nextError = String(rawError?.message || rawError || 'Failed to delete profile');
      if (mountedRef.current) {
        setError(nextError);
      }
      onLog?.(nextError, 'error');
    }
  }, [client.presets, dialogs, form.host, form.presetId, onLog, onProfilesChange, profiles]);

  const nameField = (
    <div>
      <label className="fs-conn-label" htmlFor="conn-name">Name</label>
      <Input id="conn-name" value={form.name} onChange={(event) => updateField('name', event.target.value)} placeholder="Optional, e.g. Web server" variant="input" />
    </div>
  );
  const signInField = (
    <div>
      <span className="fs-conn-label" id="conn-auth-label">Sign in with</span>
      <div className="fs-conn-segments" role="radiogroup" aria-labelledby="conn-auth-label">
        {[['password', 'Password'], ['key', 'SSH key']].map(([method, label]) => (
          <Button
            key={method}
            role="radio"
            variant="chrome"
            active={form.authMethod === method}
            aria-checked={form.authMethod === method}
            tabIndex={form.authMethod === method ? 0 : -1}
            onClick={() => updateField('authMethod', method)}
            onKeyDown={(event) => {
              if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(event.key)) return;
              event.preventDefault();
              updateField('authMethod', method === 'password' ? 'key' : 'password');
              const button = event.currentTarget;
              (button.nextElementSibling || button.previousElementSibling)?.focus();
            }}
          >
            {label}
          </Button>
        ))}
      </div>
    </div>
  );
  const startField = (
    <div>
      <label className="fs-conn-label" htmlFor="conn-path">Start in folder</label>
      <Input id="conn-path" value={form.remotePath} onChange={(event) => updateField('remotePath', event.target.value)} placeholder="/" variant="input" />
      {family === 's3' && <div className="fs-conn-help">/ shows your buckets, /bucket/folder opens one.</div>}
    </div>
  );

  const address = creds && `${creds.username}@${creds.host}${creds.port && Number(creds.port) !== 22 ? `:${creds.port}` : ''}`;

  return (
    <div className={`fs-connection-sidebar${inPane ? ' fs-connection-sidebar--pane' : ''}`}>
      {inPane ? <h2 className="fs-conn-title">{openingName.trim() ? connectionLabel : 'Connect to a server'}</h2> : <div className="fs-conn-header">
        <div className="fs-conn-brand">
          <FireSendLogo size={32} />
          <div className="fs-conn-identity">
            <div className="fs-conn-product">FireSend</div>
            <div
              className={`fs-connection-indicator${isConnected ? ' fs-connection-indicator--connected' : ' fs-connection-indicator--disconnected'}`}
              role="status"
              title={connectionLabel}
            >
              {connectionLabel}
            </div>
          </div>
          {/* Minimize / collapse button */}
          {onCollapse && (
            <IconButton
              aria-label="Collapse sidebar" title="Collapse sidebar"
              onClick={onCollapse}
              variant="icon"
            >
              <AppIcon name="chevron-left" size={14} />
            </IconButton>
          )}
        </div>
        {!creds && showDisconnectedHint && (
          <div className="fs-conn-hint">
            <IconButton
              aria-label="Dismiss hint"
              title="Dismiss"
              onClick={() => setShowDisconnectedHint(false)}
              variant="icon"
            >
              <AppIcon name="close" size={12} />
            </IconButton>
            Pick a saved server or fill in the form. Your local files work without a connection.
          </div>
        )}
      </div>}

      <div className="fs-conn-body">
        {creds && (
          <>
            <div className="fs-conn-active">
              <div className="fs-conn-active-name fs-path-truncate" title={activeProfile?.name || creds.host}>{activeProfile?.name || creds.host}</div>
              <div className="fs-path-truncate" title={address}>{address}</div>
              <div>Folder: {creds.remotePath || '/'}</div>
              {activeCount > 0 && (
                <div>{activeCount} {activeCount === 1 ? 'transfer' : 'transfers'} in the queue</div>
              )}
              <div className="fs-conn-active-actions">
                {creds.sessionId && !isConnected && (
                  <Button onClick={needsTrust ? checkServerKey : reconnect} disabled={reconnecting || (needsTrust && busy)} variant="chrome">
                    {needsTrust ? (activeSftp ? 'Check server key' : 'Check certificate') : 'Reconnect'}
                  </Button>
                )}
                <Button onClick={onDisconnected} variant="chrome" aria-label="Disconnect" title="Disconnect">
                  Disconnect
                </Button>
                <Button onClick={() => setShowDetails(!showDetails)} variant="chrome" aria-expanded={showDetails}>
                  Edit details
                </Button>
                <Button onClick={() => { applyPreset(''); setShowDetails(true); }} variant="chrome">
                  New connection
                </Button>
              </div>
            </div>
            {activeSftp && <details className="fs-conn-second-server">
              <summary>Copy between two servers{relayCreds ? ' - connected' : ''}</summary>
              <div className="fs-conn-second-server-body">
                <div className="fs-conn-help">
                  Connect a second server, then right-click files and choose "Copy to second server". Files go
                  straight from one server to the other; nothing is saved on this PC.
                </div>
                {relayCreds ? (
                  <>
                    <div>Connected to {relayCreds.username}@{relayCreds.host}</div>
                    <Button onClick={disconnectRelayTarget} disabled={relayBusy} variant="chrome">
                      {relayBusy ? 'Disconnecting...' : 'Disconnect second server'}
                    </Button>
                  </>
                ) : (
                  <>
                    <div>
                      <label className="fs-conn-label" htmlFor="conn-second-server">Second server</label>
                      <Select
                        id="conn-second-server"
                        value={relayPresetId}
                        onChange={(event) => {
                          setRelayPresetId(event.target.value);
                          // They belong to the server chosen before.
                          setRelayPassword('');
                          setRelayPrivateKey('');
                          setRelayPassphrase('');
                        }}
                        variant="select"
                      >
                        <option value="">Choose a saved server</option>
                        {profiles.filter((p) => p.id !== creds.profileId && isSftp(p.protocol)).map((profile) => (
                          <option key={profile.id} value={profile.id}>{profile.name}</option>
                        ))}
                      </Select>
                    </div>
                    {!secondServerUsesKey && (
                      <div>
                        <label className="fs-conn-label" htmlFor="conn-second-password">Password</label>
                        <Input
                          id="conn-second-password"
                          value={relayPassword}
                          onChange={(event) => setRelayPassword(event.target.value)}
                          placeholder="Leave empty to use the saved one"
                          type="password"
                          variant="input"
                        />
                      </div>
                    )}
                    {secondServerUsesKey && (
                      <>
                        <div>
                          <label className="fs-conn-label" htmlFor="conn-second-key">Private key</label>
                          <Textarea
                            id="conn-second-key"
                            value={relayPrivateKey}
                            onChange={(event) => setRelayPrivateKey(event.target.value)}
                            placeholder="Leave empty to use the saved one"
                            rows={2}
                            variant="input"
                          />
                        </div>
                        <div>
                          <label className="fs-conn-label" htmlFor="conn-second-passphrase">Key passphrase</label>
                          <Input
                            id="conn-second-passphrase"
                            value={relayPassphrase}
                            onChange={(event) => setRelayPassphrase(event.target.value)}
                            type="password"
                            variant="input"
                          />
                        </div>
                      </>
                    )}
                    <Button
                      onClick={() => connectRelayTarget()}
                      disabled={relayBusy || !relayPresetId || busy}
                      variant="chrome"
                    >
                      {relayBusy ? 'Connecting...' : 'Connect second server'}
                    </Button>
                  </>
                )}
              </div>
            </details>}
          </>
        )}

        {showConnectionForm && (
          <>
            <div>
              <div className="fs-conn-saved">
                <div className="fs-conn-label">Saved servers</div>
                {!creds && form.presetId && (
                  <Button onClick={handleDeletePreset} disabled={busy} variant="chrome" title="Delete this saved server">
                    Delete
                  </Button>
                )}
              </div>
              <div className="fs-conn-pick">
                <ProfilePicker
                  profiles={profiles}
                  value={form.presetId}
                  onChange={applyPreset}
                  placeholder="New connection..."
                  connectedProfileId={creds?.profileId || ''}
                />
                <IconButton
                  onClick={() => setShowImportSshModal(true)}
                  variant="icon"
                  aria-label="Import"
                  title="Import servers from your SSH config file"
                >
                  <AppIcon name="download" size={14} />
                </IconButton>
              </div>
            </div>

            <div className="fs-conn-fields" onKeyDown={(e) => { if (e.key === 'Enter' && !busy && e.target.tagName === 'INPUT') { e.preventDefault(); testOrConnect('connect'); } }}>
              <div>
                <label className="fs-conn-label" htmlFor="conn-type">Server type</label>
                <Select id="conn-type" value={family} onChange={event => changeType(event.target.value)} variant="select">
                  <option value="sftp">SFTP (SSH)</option>
                  <option value="webdav">WebDAV</option>
                  <option value="s3">S3 storage</option>
                  <option value="ftps">FTPS (encrypted FTP)</option>
                  <option value="ftp">FTP (not encrypted)</option>
                </Select>
                {(family === 'webdav' || family === 's3') && (
                  <label className="fs-conn-label fs-conn-check" htmlFor="conn-https">
                    <Checkbox id="conn-https" checked={encrypted} onChange={event => changeType(event.target.checked ? family : `${family}-http`)} />
                    Secure connection (HTTPS)
                  </label>
                )}
                {family === 'ftps' && (
                  <>
                    <label className="fs-conn-label" htmlFor="conn-encryption">Encryption</label>
                    <Select id="conn-encryption" value={form.protocol} onChange={event => changeType(event.target.value)} variant="select">
                      <option value="ftps">Explicit (port 21)</option>
                      <option value="ftps-implicit">Implicit (port 990)</option>
                    </Select>
                  </>
                )}
                {!encrypted && <div role="status" className="fs-conn-warning">Your password and files travel unencrypted. Use FTPS or HTTPS when the server offers it.</div>}
              </div>
              {!inPane && nameField}
              <div>
                <label className="fs-conn-label" htmlFor="conn-host">Server address</label>
                <Input
                  id="conn-host"
                  value={form.host}
                  onChange={(event) => {
                    updateField('host', event.target.value);
                    setHostFeedback('');
                  }}
                  onPaste={(event) => {
                    const pastedText = event.clipboardData?.getData('text');
                    if (pastedText) {
                      event.preventDefault();
                      parseHost(pastedText);
                    }
                  }}
                  onKeyDown={event => { if (event.key === 'Enter') parseHost(event.target.value); }}
                  onBlur={(event) => parseHost(event.target.value)}
                  placeholder="e.g. files.example.com or 203.0.113.10"
                  aria-describedby={hostFeedback ? 'conn-host-feedback' : undefined}
                  variant="input"
                />
                {family === 'webdav' && <div className="fs-conn-help">Paste the address your provider shows, e.g. https://cloud.example.com/remote.php/dav/files/me</div>}
                {hostFeedback && <div className="fs-conn-help" id="conn-host-feedback">{hostFeedback}</div>}
              </div>
              <div className="fs-conn-login">
                <div>
                  <label className="fs-conn-label" htmlFor="conn-user">{family === 's3' ? 'Access key' : 'Username'}</label>
                  <Input id="conn-user" value={form.username} onChange={(event) => updateField('username', event.target.value)} variant="input" />
                </div>
                <div>
                  <label className="fs-conn-label" htmlFor="conn-port">Port</label>
                  <Input id="conn-port" value={form.port} onChange={(event) => updateField('port', event.target.value)} placeholder={String(defaultPort)} type="number" min="1" max="65535" variant="input" />
                </div>
              </div>
              {inPane && ssh && signInField}
              {!ssh || form.authMethod === 'password' ? (
                <div key="password">
                  <label className="fs-conn-label" htmlFor="conn-password">{family === 's3' ? 'Secret key' : 'Password'}</label>
                  <Input id="conn-password" value={form.password} onChange={(event) => updateField('password', event.target.value)} type="password" variant="input" />
                </div>
              ) : (
                <div key="key" className="fs-conn-fields">
                  <div>
                    <label className="fs-conn-label" htmlFor="conn-key-file">Key file</label>
                    <div className="fs-conn-key-file">
                      <Input id="conn-key-file" value={form.identityFile} onChange={(event) => setKeyFile(event.target.value)} placeholder="e.g. ~/.ssh/id_ed25519" aria-describedby="conn-key-file-help" variant="input" />
                      <Button variant="chrome" onClick={chooseKeyFile}>Browse...</Button>
                    </div>
                    <div className="fs-conn-help" id="conn-key-file-help">Read each time you connect, never copied.</div>
                  </div>
                  <div>
                    <label className="fs-conn-label" htmlFor="conn-key">Private key</label>
                    <Textarea id="conn-key" value={form.privateKey} onChange={(event) => updateField('privateKey', event.target.value)} rows={4} placeholder="Or paste the private key text (-----BEGIN ... KEY-----)" variant="input" />
                  </div>
                </div>
              )}
              {!inPane && startField}
            </div>

            <Button
              onClick={() => setShowAdvanced((value) => !value)}
              aria-expanded={showAdvanced}
                variant="chrome"
              className="fs-conn-more"
            >
              <AppIcon name={showAdvanced ? 'chevron-up' : 'chevron-down'} size={12} />
              <span>More options</span>
            </Button>

            {showAdvanced && (
              <div className="fs-conn-fields">
                {inPane ? <>{nameField}{startField}</> : ssh && signInField}
                {ssh && <>
                {form.authMethod === 'key' && (
                  <div>
                    <label className="fs-conn-label" htmlFor="conn-passphrase">Key passphrase</label>
                    <Input id="conn-passphrase" value={form.passphrase} onChange={(event) => updateField('passphrase', event.target.value)} type="password" variant="input" />
                  </div>
                )}
                <div>
                  <label className="fs-conn-label" htmlFor="conn-jump">Jump host</label>
                  <Input id="conn-jump" value={form.proxyJump} onChange={(event) => updateField('proxyJump', event.target.value)} placeholder="e.g. user@gateway.example.com:22" aria-describedby="conn-jump-help" variant="input" />
                  <div className="fs-conn-help" id="conn-jump-help">Optional. FireSend connects through this server, with the same password or key. Separate several with commas.</div>
                </div>
                <div>
                  <label className="fs-conn-label" htmlFor="conn-fingerprint">Expected host key fingerprint</label>
                  <Input id="conn-fingerprint" value={form.fingerprint} onChange={(event) => updateField('fingerprint', event.target.value)} aria-describedby="conn-fingerprint-help" variant="input" />
                  <div className="fs-conn-help" id="conn-fingerprint-help">Optional. FireSend refuses the server if its key does not match.</div>
                </div>
                <div>
                  <label className="fs-conn-label fs-conn-check" htmlFor="conn-remote-exec">
                    <Checkbox id="conn-remote-exec" checked={form.allowRemoteExec} onChange={(event) => updateField('allowRemoteExec', event.target.checked)} aria-describedby="conn-remote-exec-help" />
                    Let FireSend run commands on this server
                  </label>
                  <div className="fs-conn-help" id="conn-remote-exec-help">Needed for checksums and fast folder transfers. Turn off for servers that only allow file transfer.</div>
                </div>
                </>}
                {[
                  ['uploadConflictPolicy', 'conn-upload-conflict', 'If an uploaded file already exists'],
                  ['downloadConflictPolicy', 'conn-download-conflict', 'If a downloaded file already exists'],
                ].map(([field, id, label]) => (
                  <div key={id}>
                    <label className="fs-conn-label" htmlFor={id}>{label}</label>
                    <Select id={id} value={form[field]} onChange={(event) => updateField(field, event.target.value)} variant="select">
                      <option value="">Use the app setting</option>
                      <option value="overwrite">Replace it</option>
                      <option value="rename">Keep both</option>
                      <option value="skip">Skip it</option>
                    </Select>
                  </div>
                ))}
                {ssh && <div>
                  <label className="fs-conn-label" htmlFor="conn-verify">Check every file with SHA-256 after transfer</label>
                  <Select
                    id="conn-verify"
                    value={{ true: 'on', false: 'off' }[form.integrityVerifySha256] ?? ''}
                    onChange={(event) => updateField('integrityVerifySha256', { on: true, off: false }[event.target.value] ?? null)}
                    variant="select"
                  >
                    <option value="">Use the app setting</option>
                    <option value="on">Always</option>
                    <option value="off">Never</option>
                  </Select>
                </div>}
              </div>
            )}
          </>
        )}

        {showConnectionForm && (
          <label className="fs-conn-label fs-conn-check" htmlFor="conn-reconnect">
            <Checkbox id="conn-reconnect" checked={reconnectOnStart} onChange={changeReconnectOnStart} />
            Reconnect to last server on startup
          </label>
        )}

        {notSavedNotice && creds && (
          <div role="status" className="fs-conn-warning">
            {notSavedNotice}
          </div>
        )}

        {error && (
          <div className="fs-conn-error" ref={errorRef}>
            <div>{error}</div>
          </div>
        )}
      </div>

      {showConnectionForm && (
        <div className="fs-conn-footer">
          <Button onClick={() => testOrConnect('connect')} disabled={busy} variant="chrome" active>
            {busy ? 'Working...' : creds && !needsTrust ? 'Reconnect' : 'Connect'}
          </Button>
          <div className="fs-conn-secondary">
            <Button onClick={() => testOrConnect('test')} disabled={busy} variant="chrome" aria-label="Test connection">
              Test
            </Button>
            <Button onClick={handleSavePreset} disabled={busy} variant="chrome">
              Save
            </Button>
          </div>
        </div>
      )}

      {/* ────── Test Connection Result Popup (Rendered into document.body to center in main app window) ────── */}
      {testResult && typeof document !== 'undefined' && createPortal(
        <ModalOverlay variant="overlay" onClick={(e) => { if (e.target === e.currentTarget) setTestResult(null); }}>
          <ModalPanel ref={testPanelRef} variant="card" role="dialog" aria-modal="true" aria-labelledby="conn-test-title">
            <div className="fs-modal-header">
              <h2 className="fs-modal-title" id="conn-test-title">
                {testResult.status === 'ok' ? 'Connection works' : testResult.status === 'error' ? 'Connection failed' : 'Testing...'}
              </h2>
              <IconButton variant="icon" onClick={() => setTestResult(null)} aria-label="Close" title="Close">
                <AppIcon name="close" size={14} />
              </IconButton>
            </div>
            <div className="fs-modal-body fs-conn-test">
              {testResult.logs.map((line, i) => (
                <div key={i} className={line.startsWith('Error') ? 'fs-danger' : undefined}>{line}</div>
              ))}
            </div>
            {testResult.status !== 'pending' && (
              <div className="fs-modal-footer"><Button onClick={() => setTestResult(null)} variant="chrome" active>Close</Button></div>
            )}
          </ModalPanel>
        </ModalOverlay>,
        document.body
      )}

      <ImportSshConfigModal
        isOpen={showImportSshModal}
        onClose={() => setShowImportSshModal(false)}
        onImportSuccess={onProfilesChange}
      />
    </div>
  );
}
