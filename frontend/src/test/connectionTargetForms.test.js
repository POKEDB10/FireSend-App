import { expect, it } from 'vitest';
import { parseConnectionTarget, parseSshTarget } from '../utils/connectionTarget.js';
import { parseDeepLinkUrl } from '../hooks/useDeepLink.js';

it('user@host:/path as scp writes it gives the host and the path', () => {
  expect(parseConnectionTarget('deploy@web.example.test:/var/www')).toMatchObject({
    isSupported: true, host: 'web.example.test', username: 'deploy', port: null, remotePath: '/var/www',
  });
});

it('something that is no port after the host is refused, and so is a port that does not exist', () => {
  expect(parseConnectionTarget('deploy@web.example.test:www').isSupported).toBe(false);
  expect(parseConnectionTarget('web.example.test:70000').isSupported).toBe(false);
  expect(parseConnectionTarget('web.example.test:0').isSupported).toBe(false);
});

it('%20 in a link is a space', () => {
  expect(parseConnectionTarget('sftp://u@web.example.test/my%20files/a.txt').remotePath).toBe('/my files/a.txt');
  expect(parseDeepLinkUrl('sftp://u@web.example.test/my%20files/a.txt').path).toBe('my files/a.txt');
  expect(parseDeepLinkUrl('sftp://u@web.example.test/a%0Ab')).toBeNull();
  expect(parseConnectionTarget('sftp://u@web.example.test/100%').remotePath).toBe('/100%');
});

it('the address of a website is tried on the SSH port, without its password and path', () => {
  expect(parseSshTarget('https://alice:pw@cloud.example.test/files')).toMatchObject({
    host: 'cloud.example.test', port: 22, username: 'alice', password: null, remotePath: null,
    feedback: 'FireSend connects over SFTP (SSH) only: cloud.example.test on port 22.',
  });
  expect(parseSshTarget('sftp://u@box.example.test:2222')).toMatchObject({ port: 2222, username: 'u' });
});
