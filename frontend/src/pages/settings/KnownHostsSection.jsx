import { useEffect, useState } from 'react';
import { Button } from '../../components/ui/Button.jsx';
import { SettingsGroup, SettingsRow } from './SettingField.jsx';
import { formatDateTime } from '../../utils/displayFormat.js';

export default function KnownHostsSection({ client }) {
  const [hosts, setHosts] = useState(null);
  const [loadError, setLoadError] = useState('');
  const [removeError, setRemoveError] = useState('');
  const [selection, setSelection] = useState(null);
  const [removing, setRemoving] = useState(false);
  const [revision, setRevision] = useState(0);

  useEffect(() => {
    let active = true;
    client.knownHosts.list()
      .then((list) => { if (active) setHosts(list); })
      .catch((error) => { if (active) setLoadError(String(error?.message || error)); });
    return () => { active = false; };
  }, [client, revision]);

  const confirmRemove = async () => {
    setRemoving(true);
    setRemoveError('');
    try {
      await client.knownHosts.remove(selection);
    } catch (error) {
      setRemoveError(String(error?.message || error));
    } finally {
      setSelection(null);
      setHosts(null);
      setLoadError('');
      setRemoving(false);
      setRevision((current) => current + 1);
    }
  };

  return (
    <SettingsGroup title="Trusted server keys">
      {(removeError || loadError) && <p role="alert">{removeError || loadError}</p>}
      {!hosts && !loadError && <p role="status">Loading...</p>}
      {hosts?.length === 0 && <p>No trusted server keys yet.</p>}
      {hosts?.map(({ host, keys }) => (
        <div key={host}>
          <h3>{host}</h3>
          {keys.map(({ keyType, fingerprint, fingerprintSha256, firstTrustedAt, lastSeenAt, learned }) => {
            const certificate = keyType === 'tls-certificate';
            const type = certificate ? 'Certificate' : keyType || 'unknown type';
            const selected = selection?.host === host && selection.keyType === keyType && selection.fingerprint === fingerprint;
            return (
              <SettingsRow
                key={JSON.stringify([keyType, fingerprint])}
                label={<>{type} <code>{fingerprintSha256 || fingerprint}</code></>}
                help={`${learned === true ? 'Shown by the server itself' : 'Trusted'} ${formatDateTime(firstTrustedAt)}, last seen ${formatDateTime(lastSeenAt)}`}
              >
                {selected ? (
                  <div role="group" aria-label={certificate ? 'Confirm certificate removal' : 'Confirm key removal'}>
                    <p>{certificate ? `Remove certificate for ${host}? FireSend will ask you to check the certificate again the next time you connect.` : <>Remove {type} key for {host}? FireSend will ask you to check the key again the next time you connect.</>}</p>
                    <Button variant="chrome" className="fs-chrome-btn--danger" disabled={removing} onClick={confirmRemove}>Remove</Button>{' '}
                    <Button variant="chrome" disabled={removing} onClick={() => setSelection(null)}>Keep</Button>
                  </div>
                ) : (
                  <Button variant="chrome" disabled={selection !== null} onClick={() => setSelection({ host, keyType, fingerprint })}>Remove...</Button>
                )}
              </SettingsRow>
            );
          })}
        </div>
      ))}
    </SettingsGroup>
  );
}
