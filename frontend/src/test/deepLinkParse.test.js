import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';
import { parseDeepLinkUrl } from '../hooks/useDeepLink.js';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');

it.each([
  ['firesend://focus', { action: 'focus', profile: '', path: '' }],
  ['firesend://', { action: 'focus', profile: '', path: '' }],
  ['firesend:connect?profile=Web%20server', { action: 'connect', profile: 'Web server', path: '' }],
  ['FIRESEND://OPEN?profile=web&path=%2Fvar%2Fwww%2Findex.html', { action: 'open', profile: 'web', path: '/var/www/index.html' }],
  // A remote path is passed on as written; the viewer names its local temp copy safely.
  ['firesend://open?profile=web&path=..%2F..%2Fetc%2Fpasswd', { action: 'open', profile: 'web', path: '../../etc/passwd' }],
])('reads %s', (url, expected) => {
  expect(parseDeepLinkUrl(url)).toEqual(expected);
});

it('reads an sftp endpoint with a path only after user@host', () => {
  expect(parseDeepLinkUrl('sftp://deploy@files.example.com:2222/srv/a.txt')).toMatchObject({
    action: 'endpoint', scheme: 'sftp', endpoint: 'sftp://deploy@files.example.com:2222/srv/a.txt', path: 'srv/a.txt',
  });
  expect(parseDeepLinkUrl('ssh://files.example.com/x')).toMatchObject({ action: 'endpoint', path: '' });
});

it.each([
  ['empty', ''],
  ['wrong scheme', 'https://example.com/?profile=web'],
  ['javascript scheme', 'javascript:alert(1)'],
  ['unknown action', 'firesend://delete?profile=web'],
  ['raw control character', 'firesend://open?profile=web&path=/a\u0007b'],
  ['raw newline inside', 'firesend://connect?profile=web\nfiresend://open'],
  ['percent-encoded NUL in path', 'firesend://open?profile=web&path=%2Fa%00b'],
  ['percent-encoded newline in profile', 'firesend://connect?profile=web%0Aother'],
  ['DEL character', 'firesend://connect?profile=we\u007fb'],
  ['over 2048 characters', `firesend://open?profile=web&path=/${'a'.repeat(2048)}`],
  ['control character in an sftp link', 'sftp://deploy@host/\u0000'],
])('refuses %s', (_label, url) => {
  expect(parseDeepLinkUrl(url)).toBeNull();
});

it('a link that cannot be acted on tells the user instead of only logging', () => {
  const main = readFileSync(join(SRC, 'main.jsx'), 'utf8');
  expect(main).not.toMatch(/console\.warn\([^)]*[Dd]eep[- ]link/);
  expect(main).toContain("failure = 'Could not open the link'");
  expect(main).toContain('askToTrustKey({ client, dialogs, error, host: profile.host })');
});
