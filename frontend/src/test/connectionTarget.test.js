import { describe, expect, it } from 'vitest';
import { parseConnectionTarget } from '../utils/connectionTarget.js';

describe('Multi-Protocol Connection Target Auto-Parser', () => {
  it('handles empty or whitespace inputs gracefully', () => {
    const res = parseConnectionTarget('');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('sftp');
    expect(res.host).toBe('');
    expect(res.port).toBe(null);
  });

  it('parses standard SFTP URL with user, password, port, and path', () => {
    const res = parseConnectionTarget('sftp://root:supersecret@192.168.1.100:2222/var/www/html');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('sftp');
    expect(res.host).toBe('192.168.1.100');
    expect(res.port).toBe(2222);
    expect(res.username).toBe('root');
    expect(res.password).toBe('supersecret');
    expect(res.remotePath).toBe('/var/www/html');
  });

  it('parses SSH user@host:port syntax', () => {
    const res = parseConnectionTarget('deploy@prod.example.com:2200');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('sftp');
    expect(res.host).toBe('prod.example.com');
    expect(res.port).toBe(2200);
    expect(res.username).toBe('deploy');
  });

  it('parses IPv6 addresses with port', () => {
    const res = parseConnectionTarget('[2001:db8::1]:2022');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('sftp');
    expect(res.host).toBe('2001:db8::1');
    expect(res.port).toBe(2022);
  });

  it('auto-detects WebDAV / HTTPS URLs and extracts credentials and remote paths', () => {
    const res = parseConnectionTarget('https://alice:token123@cloud.myserver.org/remote.php/dav/files/alice/');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('webdav');
    expect(res.host).toBe('cloud.myserver.org');
    expect(res.port).toBe(443);
    expect(res.username).toBe('alice');
    expect(res.password).toBe('token123');
    expect(res.remotePath).toBe('/remote.php/dav/files/alice/');
  });

  it('auto-detects webdav:// scheme with custom port', () => {
    const res = parseConnectionTarget('webdav://admin@nas.local:8080/webdav');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('webdav-http');
    expect(res.host).toBe('nas.local');
    expect(res.port).toBe(8080);
    expect(res.username).toBe('admin');
    expect(res.remotePath).toBe('/webdav');
  });

  it('auto-detects FTPS URLs', () => {
    const res = parseConnectionTarget('ftps://backup_user:ftpPass@ftp.company.com:21/archive');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('ftps');
    expect(res.host).toBe('ftp.company.com');
    expect(res.port).toBe(21);
    expect(res.username).toBe('backup_user');
    expect(res.password).toBe('ftpPass');
    expect(res.remotePath).toBe('/archive');
  });

  it('auto-detects S3 object storage endpoints', () => {
    const res = parseConnectionTarget('s3://AKIAEXAMPLE:SECRETKEY@s3.us-east-1.amazonaws.com/my-bucket');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('s3');
    expect(res.host).toBe('s3.us-east-1.amazonaws.com');
    expect(res.port).toBe(443);
    expect(res.username).toBe('AKIAEXAMPLE');
    expect(res.password).toBe('SECRETKEY');
    expect(res.remotePath).toBe('/my-bucket');
  });

  it('auto-detects Windows UNC SMB share paths', () => {
    const res = parseConnectionTarget('\\\\192.168.1.50\\Engineering\\Builds');
    expect(res.isSupported).toBe(true);
    expect(res.protocol).toBe('smb');
    expect(res.host).toBe('192.168.1.50');
    expect(res.port).toBe(445);
    expect(res.remotePath).toBe('/Engineering/Builds');
  });
});

it.each([
  ['https', 'webdav', 443], ['webdavs', 'webdav', 443], ['davs', 'webdav', 443],
  ['http', 'webdav-http', 80], ['webdav', 'webdav-http', 80], ['dav', 'webdav-http', 80],
  ['ftps', 'ftps', 21], ['ftp', 'ftp', 21], ['s3', 's3', 443],
  ['sftp', 'sftp', 22], ['ssh', 'sftp', 22],
])('parses %s with its default port', (scheme, protocol, port) => {
  expect(parseConnectionTarget(`${scheme}://box`)).toMatchObject({ protocol, port });
});

it('recognizes implicit FTPS and preserves the type without a scheme', () => {
  expect(parseConnectionTarget('ftps://box:990')).toMatchObject({ protocol: 'ftps-implicit', port: 990 });
  expect(parseConnectionTarget('box:990', 's3')).toMatchObject({ protocol: 's3', port: 990 });
});
