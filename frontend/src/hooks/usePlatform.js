import { useEffect, useState } from 'react';
import { desktopClient } from '../client/desktopClient.ts';

let platformPromise;

export function usePlatform(client = desktopClient) {
  const [platform, setPlatform] = useState('');

  useEffect(() => {
    let active = true;
    platformPromise ??= Promise.resolve()
      .then(() => client?.system?.platform?.())
      .then((os) => (os === 'windows' || os === 'linux' || os === 'macos' ? os : ''))
      .catch(() => '');

    platformPromise.then((os) => {
      if (active) setPlatform(os);
    });
    return () => { active = false; };
  }, [client]);

  return platform;
}

export function platformWords(platform) {
  if (platform === 'linux') return { fileManager: 'file manager', trash: 'Trash' };
  if (platform === 'macos') return { fileManager: 'Finder', trash: 'Trash' };
  return { fileManager: 'Explorer', trash: 'Recycle Bin' };
}

export function resetPlatformCacheForTests() {
  platformPromise = undefined;
}
