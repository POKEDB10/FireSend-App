const LAST_SERVER_KEY = 'firesend.lastServer.v1';

export function rememberServer(profileId) {
  try {
    window.localStorage.setItem(LAST_SERVER_KEY, profileId);
  } catch {
    // Storage is full: the next start does not reconnect.
  }
}

export const lastServer = () => window.localStorage.getItem(LAST_SERVER_KEY);

/** "Reconnect to last server on startup": signs in to the server used last, if that is wished and it is still saved. */
export async function reconnectLast(client, connect, showName) {
  const last = lastServer();
  if (!last || !(await client.settings.get()).reconnectOnStart) return;
  const profile = (await client.presets.list()).find((one) => one.id === last);
  if (!profile) return;
  showName(profile.name || profile.host);
  await connect(profile, { failure: 'Could not reconnect' });
}
