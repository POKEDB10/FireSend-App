export const serverTypes = [
  { value: 'sftp', family: 'sftp', port: 22, encrypted: true },
  { value: 'webdav', family: 'webdav', port: 443, encrypted: true },
  { value: 'webdav-http', family: 'webdav', port: 80, encrypted: false },
  { value: 's3', family: 's3', port: 443, encrypted: true },
  { value: 's3-http', family: 's3', port: 80, encrypted: false },
  { value: 'ftps', family: 'ftps', port: 21, encrypted: true },
  { value: 'ftps-implicit', family: 'ftps', port: 990, encrypted: true },
  { value: 'ftp', family: 'ftp', port: 21, encrypted: false },
] as const;

export function serverType(protocol?: string | null) {
  return serverTypes.find(type => type.value === protocol) ?? serverTypes[0];
}

export function isSftp(protocol?: string | null) {
  return serverType(protocol).family === 'sftp';
}
