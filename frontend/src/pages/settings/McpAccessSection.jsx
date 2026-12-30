import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Button } from '../../components/ui/Button.jsx';
import { Input, Select } from '../../components/ui/Input.jsx';
import { Switch } from '../../components/ui/Switch.jsx';
import { platformWords, usePlatform } from '../../hooks/usePlatform.js';
import { SettingsGroup, SettingsRow } from './SettingField.jsx';

const ACCESS_MODES = [
  ['read_write_no_delete', 'Read and write, no deletes'],
  ['read_only', 'Read only'],
  ['full_access', 'Full access'],
  ['disabled', 'No access'],
];

const MODE_HELP = {
  read_write_no_delete: 'Assistants can list, read, upload and download. Deleting is blocked.',
  read_only: 'Assistants can list and read files. Changes and transfers are blocked.',
  full_access: 'Assistants can also delete. Each delete must be confirmed by a second call.',
  disabled: 'Assistants cannot see this connection.',
};

const plural = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;

// mcp_install_client_config targets. "all" is not offered: each app is set up on purpose.
const CLIENT_APPS = [
  ['claude', 'Claude Desktop'],
  ['cursor', 'Cursor'],
  ['vscode', 'VS Code'],
  ['windsurf', 'Windsurf'],
  ['antigravity', 'Antigravity'],
  ['copilot', 'Copilot CLI'],
];

export default function McpAccessSection({ client }) {
  const { trash } = platformWords(usePlatform(client));
  const deleteLabel = `Allow moving local files to the ${trash}`;
  const [status, setStatus] = useState(undefined);
  const [profiles, setProfiles] = useState([]);
  const [profileId, setProfileId] = useState('');
  const [policy, setPolicy] = useState(null);
  const [saving, setSaving] = useState(false);
  const [message, setMessage] = useState('');
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return undefined;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);
  const [settingUp, setSettingUp] = useState('');
  const [setupMessage, setSetupMessage] = useState('');
  // App-wide folder limit (mcp_get_global_policy): binds every local MCP tool, with or without a connection. null = not loaded.
  const [appRoot, setAppRoot] = useState(null);
  const [appRootSaving, setAppRootSaving] = useState(false);
  const [appRootMessage, setAppRootMessage] = useState('');
  // Folder the backend holds, and the Recycle Bin switch (allowLocalDelete, off by default). null = not loaded.
  const [savedAppRoot, setSavedAppRoot] = useState('');
  const [appDelete, setAppDelete] = useState(null);
  const [appDeleteSaving, setAppDeleteSaving] = useState(false);
  const [appDeleteMessage, setAppDeleteMessage] = useState('');
  // One answer for all connections (readOnly). null = not loaded.
  const [readOnly, setReadOnly] = useState(null);
  const [readOnlySaving, setReadOnlySaving] = useState(false);
  const [readOnlyMessage, setReadOnlyMessage] = useState('');

  useEffect(() => {
    let alive = true;
    const poll = () => invoke('mcp_get_bridge_status')
      .then((r) => { if (alive) setStatus(r?.ok ? r.data : null); })
      .catch(() => { if (alive) setStatus(null); });
    poll();
    const timer = setInterval(poll, 3000);
    invoke('profiles_list')
      .then((r) => {
        if (!alive) return;
        const list = r?.ok && Array.isArray(r.data) ? r.data : [];
        setProfiles(list);
        setProfileId((current) => current || list[0]?.id || '');
      })
      .catch(() => {});
    invoke('mcp_get_global_policy')
      .then((r) => {
        if (!alive) return;
        if (r?.ok) {
          setAppRoot(r.data?.allowedLocalRoot || '');
          setSavedAppRoot(r.data?.allowedLocalRoot || '');
          setAppDelete(!!r.data?.allowLocalDelete);
          setReadOnly(!!r.data?.readOnly);
        } else {
          setAppRootMessage(r?.error || 'Could not load the folder limit.');
        }
      })
      .catch((err) => { if (alive) setAppRootMessage(String(err?.message || err)); });
    return () => { alive = false; clearInterval(timer); };
  }, []);

  useEffect(() => {
    if (!profileId) return undefined;
    let alive = true;
    invoke('mcp_get_profile_policy', { profileId })
      .then((r) => {
        if (!alive) return;
        if (r?.ok && r.data) setPolicy(r.data);
        else setMessage(r?.error || 'Could not load the access for this connection.');
      })
      .catch((err) => { if (alive) setMessage(String(err?.message || err)); });
    return () => { alive = false; };
  }, [profileId]);

  const chooseProfile = (id) => {
    setPolicy(null);
    setMessage('');
    setProfileId(id);
  };

  const changePolicy = (change) => {
    setPolicy({ ...policy, ...change });
    setMessage('');
  };

  const save = async () => {
    setSaving(true);
    setMessage('');
    try {
      const r = await invoke('mcp_set_profile_policy', {
        profileId,
        policy: {
          ...policy,
          allowedRemoteRoot: policy.allowedRemoteRoot?.trim() || null,
          allowedLocalRoot: policy.allowedLocalRoot?.trim() || null,
        },
      });
      setMessage(r?.ok ? 'Saved.' : (r?.error || 'Could not save.'));
    } catch (err) {
      setMessage(String(err?.message || err));
    } finally {
      setSaving(false);
    }
  };

  // The backend stores the whole policy: always send what is saved, plus the one change.
  const savePolicy = (change) => invoke('mcp_set_global_policy', { policy: { allowedLocalRoot: savedAppRoot || null, allowLocalDelete: !!appDelete, readOnly: !!readOnly, ...change } });

  const saveReadOnly = async (value) => {
    setReadOnlySaving(true);
    setReadOnlyMessage('');
    try {
      const r = await savePolicy({ readOnly: value });
      if (r?.ok) setReadOnly(value);
      setReadOnlyMessage(r?.ok ? 'Saved.' : (r?.error || 'Could not save.'));
    } catch (err) {
      setReadOnlyMessage(String(err?.message || err));
    } finally {
      setReadOnlySaving(false);
    }
  };

  const saveAppRoot = async () => {
    setAppRootSaving(true);
    setAppRootMessage('');
    try {
      const value = appRoot.trim();
      const r = await savePolicy({ allowedLocalRoot: value || null });
      if (r?.ok) {
        setAppRoot(value);
        setSavedAppRoot(value);
      }
      setAppRootMessage(r?.ok ? (value ? 'Folder limit saved.' : 'Folder limit removed.') : (r?.error || 'Could not save the folder limit.'));
    } catch (err) {
      setAppRootMessage(String(err?.message || err));
    } finally {
      setAppRootSaving(false);
    }
  };

  const saveAppDelete = async (checked) => {
    setAppDeleteSaving(true);
    setAppDeleteMessage('');
    try {
      const r = await savePolicy({ allowLocalDelete: checked });
      if (r?.ok) setAppDelete(checked);
      setAppDeleteMessage(r?.ok ? (checked ? `${trash} moves allowed.` : `${trash} moves turned off.`) : (r?.error || `Could not save the ${trash} setting.`));
    } catch (err) {
      setAppDeleteMessage(String(err?.message || err));
    } finally {
      setAppDeleteSaving(false);
    }
  };

  const setUpApp = async (target, name) => {
    setSettingUp(target);
    setSetupMessage('');
    try {
      const r = await invoke('mcp_install_client_config', { target });
      const paths = r?.data?.config_paths?.join(', ');
      setSetupMessage(r?.ok ? `Added FireSend to ${paths || name}. Restart ${name} to use it.` : (r?.error || `Could not set up ${name}.`));
    } catch (err) {
      setSetupMessage(String(err?.message || err));
    } finally {
      setSettingUp('');
    }
  };

  const copyEndpoint = () => {
    navigator.clipboard?.writeText(status.endpoint).then(() => {
      setCopied(true);
    }, () => {});
  };

  let statusText = 'Checking...';
  if (status === null || (status && !status.enabled)) statusText = 'Not running.';
  else if (status) statusText = `Running. ${plural(status.activeClients, 'assistant')} connected, ${plural(status.totalToolCalls, 'tool call')} so far.`;
  const mode = policy?.accessMode || 'read_write_no_delete';

  const textField = (id, label, help, placeholder, value, disabled, onChange, after) => (
    <SettingsRow wide label={label} htmlFor={id} help={help}>
      <Input id={id} type="text" variant="settings" placeholder={placeholder} value={value} disabled={disabled} onChange={(e) => onChange(e.target.value)} />
      {after}
    </SettingsRow>
  );

  return (
    <>
      <SettingsGroup title="MCP server">
        <SettingsRow label={<span role="status">{statusText}</span>} help="Claude Desktop, Cursor, VS Code and others reach your saved connections through this server, within the access you set below." />
        {status?.endpoint ? (
          <SettingsRow label="Pipe address" help={<code>{status.endpoint}</code>}>
            <Button variant="chrome" onClick={copyEndpoint}>{copied ? 'Copied' : 'Copy'}</Button>
          </SettingsRow>
        ) : null}
        <SettingsRow wide label="Set up an app" help={["Adds a firesend entry to the app's MCP config file and keeps everything else in it. A file that is not plain JSON is left unchanged.", setupMessage && <span role="status">{setupMessage}</span>]}>
          <div className="fs-settings-buttons">
            {CLIENT_APPS.map(([target, name]) => (
              <Button key={target} variant="chrome" disabled={Boolean(settingUp)} onClick={() => setUpApp(target, name)}>
                {settingUp === target ? 'Setting up...' : name}
              </Button>
            ))}
          </div>
        </SettingsRow>
      </SettingsGroup>

      <SettingsGroup title="What assistants may do">
        <SettingsRow label="On all servers" htmlFor="mcp-read-only" help={[readOnly ? 'Assistants can only list and read, on every connection and on this PC. No changes, transfers or commands.' : 'Assistants can read and write, within the access of each connection below.', readOnlyMessage && <span role="status">{readOnlyMessage}</span>]}>
          <Select id="mcp-read-only" variant="settings" value={readOnly ? 'read' : 'write'} disabled={readOnly === null || readOnlySaving || appRootSaving || appDeleteSaving} onChange={(e) => saveReadOnly(e.target.value === 'read')}>
            <option value="write">Read and write</option>
            <option value="read">Read only</option>
          </Select>
        </SettingsRow>
      </SettingsGroup>

      <SettingsGroup title="Files on this PC">
        {textField('mcp-app-root', 'Only inside this folder', "Every local path an assistant uses stays in it, links included. FireSend's own file lists are not limited.", 'C:\\Users\\you\\Projects (empty: any folder)', appRoot ?? '', appRoot === null, setAppRoot, <>
          {appRootMessage && <span role="status">{appRootMessage}</span>}
          <Button variant="chrome" disabled={appRoot === null || appRootSaving || appDeleteSaving || readOnlySaving || appRoot.trim() === savedAppRoot} onClick={saveAppRoot}>{appRootSaving ? 'Saving...' : 'Save folder limit'}</Button>
        </>)}
        <SettingsRow label={deleteLabel} htmlFor="mcp-local-delete" help={['Off: assistants cannot delete local files. On: each move must be confirmed by a second call and stays inside the folder above when one is set.', appDeleteMessage && <span role="status">{appDeleteMessage}</span>]}>
          <Switch
            id="mcp-local-delete"
            checked={!!appDelete}
            disabled={appDelete === null || appDeleteSaving || appRootSaving || readOnlySaving}
            onChange={(e) => saveAppDelete(e.target.checked)}
            ariaLabel={deleteLabel}
          />
        </SettingsRow>
      </SettingsGroup>

      <SettingsGroup title="Access per connection">
        {profiles.length === 0 ? (
          <p>Save a connection first; access is set per connection.</p>
        ) : (
          <>
            <SettingsRow label="Connection" htmlFor="mcp-profile">
              <Select id="mcp-profile" variant="settings" value={profileId} disabled={saving} onChange={(e) => chooseProfile(e.target.value)}>
                {profiles.map((p) => (
                  <option key={p.id} value={p.id}>{`${p.name} (${p.host}:${p.port || 22})`}</option>
                ))}
              </Select>
            </SettingsRow>
            <SettingsRow label="Access" htmlFor="mcp-access" help={readOnly && mode !== 'disabled' ? 'Counts again when "On all servers" above is back on read and write.' : MODE_HELP[mode]}>
              <Select id="mcp-access" variant="settings" value={mode} disabled={!policy || saving} onChange={(e) => changePolicy({ accessMode: e.target.value })}>
                {ACCESS_MODES.map(([id, label]) => <option key={id} value={id}>{label}</option>)}
              </Select>
            </SettingsRow>
            {textField('mcp-remote-root', 'Only inside this server folder', 'Assistants cannot reach other paths on the server.', '/var/www (empty: any folder)', policy?.allowedRemoteRoot || '', !policy || saving, (value) => changePolicy({ allowedRemoteRoot: value }))}
            {textField('mcp-local-root', 'Only inside this local folder', 'For uploads, downloads and sync previews of this connection, links included. The folder for all assistants above counts too.', 'C:\\Users\\you\\Projects (empty: any folder)', policy?.allowedLocalRoot || '', !policy || saving, (value) => changePolicy({ allowedLocalRoot: value }))}
            <SettingsRow label={<span role="status">{message}</span>}>
              <Button variant="chrome" disabled={!policy || saving} onClick={save}>{saving ? 'Saving...' : 'Save access'}</Button>
            </SettingsRow>
          </>
        )}
      </SettingsGroup>
    </>
  );
}
