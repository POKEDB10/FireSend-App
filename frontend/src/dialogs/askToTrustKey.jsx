import { formatDateTime } from '../utils/displayFormat.js';

/** `[host]:2222`, the form the list of known keys uses, as people write it. */
export function plainHost(host) {
  return String(host || '').replace(/^\[([^\]:]+)\](?=:\d+$)/, '$1');
}

function Key({ type, fingerprint, children }) {
  return (
    <div className="fs-host-key">
      <div>{type}</div>
      <code>{fingerprint}</code>
      {children}
    </div>
  );
}

/**
 * Asks about the server key that stopped a sign-in, and stores it when the user trusts it.
 * `null`: `error` is about something else. `false`: not trusted. `true`: trusted, connect again.
 */
export async function askToTrustKey({ client, dialogs, error, host }) {
  const { code, details = {} } = error ?? {};
  if (code !== 'HOST_KEY_UNKNOWN' && code !== 'HOST_KEY_MISMATCH') return null;
  const keyHost = details.host || host;
  const name = plainHost(keyHost);
  const fingerprint = details.presentedFingerprint || details.receivedFingerprint;
  const changed = code === 'HOST_KEY_MISMATCH';
  const certificate = (details.keyTypePresented || details.receivedKeyType) === 'tls-certificate';
  const what = certificate ? 'certificate' : 'key';
  // The form ssh, PuTTY and hosting panels show, so the two can be compared.
  const shown = (
    <Key type={certificate ? 'Certificate of this server' : `Key of this server${details.keyTypePresented || details.receivedKeyType ? ` (${details.keyTypePresented || details.receivedKeyType})` : ''}`}
      fingerprint={details.receivedFingerprintSha256 || fingerprint} />
  );

  if (!changed) {
    const trusted = fingerprint && await dialogs.confirm({
      title: `Trust ${name}?`,
      message: (
        <>
          You connect to this server for the first time. If you trust it, FireSend remembers its {what} and warns you when it ever changes.
          {certificate && <div>This certificate is not signed by a known authority. That is common for a NAS or a home server. Compare the fingerprint before you trust it.</div>}
          {shown}
        </>
      ),
      confirmLabel: 'Trust and connect',
      maxWidth: 480,
    });
    if (!trusted) return false;
  } else {
    const message = (
      <>
        The server may have been set up anew, or somebody may be posing as it. Ask whoever runs it before you go on.
        {shown}
        {(details.stored ?? []).map((key) => (
          <Key key={`${key.keyType}:${key.fingerprint}`} type={certificate ? 'Certificate you trusted before' : `Key you trusted before (${key.keyType || 'unknown type'})`} fingerprint={key.fingerprint}>
            <div>trusted {formatDateTime(key.firstTrusted)}, last seen {formatDateTime(key.lastSeen)}</div>
          </Key>
        ))}
        {details.trustAllowed !== true && (
          <div>{(!certificate && details.trustRefusedReason) || `If you expected this, remove the old ${what} in Settings > Advanced > Connection, then connect again.`}</div>
        )}
      </>
    );
    const title = `The ${what} of ${name} has changed`;
    if (details.trustAllowed !== true || !fingerprint) {
      await dialogs.alert({ title, message, maxWidth: 480 });
      return false;
    }
    if (!await dialogs.confirm({ title, message, confirmLabel: `Trust the new ${what}`, tone: 'danger', maxWidth: 480 })) return false;
  }
  await client.connection.trustHostKey({ host: keyHost, fingerprint });
  return true;
}
