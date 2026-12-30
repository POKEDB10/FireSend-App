import { activityLogger } from './activityLogger.js';

/** Opens a file of the server of `creds` in a file window. A link hands over the connection it has just made. */
export function openRemoteFile(client, creds, path, { name, newWindow = false } = {}) {
  const { profileId } = creds;
  const label = String(name || path.split('/').pop() || path);
  const server = creds.server || `${creds.username}@${creds.host}:${creds.port}`;
  activityLogger.log({ category: 'editor_viewer', action: 'opened_remote_file', subject: label, details: path, profileId, status: 'ok' });
  return client.files.open([{ source: 'remote', name: label, path, remotePath: path, profileId, server }], { newWindow });
}
