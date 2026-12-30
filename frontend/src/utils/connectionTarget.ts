import { serverType } from './serverType.js';

/**
 * Multi-Protocol Connection Target Auto-Parser
 * Parses connection endpoints, URLs, URIs, and user@host strings for:
 * - SFTP / SSH (sftp://, ssh://, user@host:port/path, host:port)
 * - WebDAV (webdav://, webdavs://, dav://, davs://, https://, http://)
 * - FTPS / FTP (ftps://, ftp://)
 * - S3 Object Storage (s3://)
 * - SMB / CIFS / Windows UNC (smb://, cifs://, \\server\share\path)
 */

export interface ConnectionTargetResult {
  raw: string;
  protocol: string;
  host: string;
  username: string | null;
  password: string | null;
  port: number | null;
  remotePath: string | null;
  warning: string;
  feedback: string;
  isSupported: boolean;
  changed: boolean;
}

function trimBrackets(host: unknown): string {
  if (typeof host !== 'string') return '';
  if (host.startsWith('[') && host.endsWith(']')) {
    return host.slice(1, -1);
  }
  return host;
}

function invalidResult(message: string, raw: string): ConnectionTargetResult {
  return {
    raw,
    protocol: 'sftp',
    host: typeof raw === 'string' ? raw.trim() : '',
    username: null,
    password: null,
    port: null,
    remotePath: null,
    warning: message,
    feedback: message,
    isSupported: false,
    changed: typeof raw === 'string' && raw.trim() !== raw,
  };
}

export function decodePercent(text: string): string {
  try {
    return decodeURIComponent(text);
  } catch {
    return text;
  }
}

/** For connecting: only SFTP exists, so the address of another service gives its host with the SSH port. */
export function parseSshTarget(value?: unknown): ConnectionTargetResult {
  const target = parseConnectionTarget(value);
  if (!target.isSupported || target.protocol === 'sftp') return target;
  const message = `FireSend connects over SFTP (SSH) only: ${target.host} on port 22.`;
  return { ...target, protocol: 'sftp', port: 22, password: null, remotePath: null, warning: message, feedback: message };
}

export function parseConnectionTarget(value?: unknown, currentProtocol = 'sftp'): ConnectionTargetResult {
  const raw = String(value ?? '');
  const trimmed = raw.trim();

  if (!trimmed) {
    return {
      raw,
      protocol: 'sftp',
      host: '',
      username: null,
      password: null,
      port: null,
      remotePath: null,
      warning: '',
      feedback: '',
      isSupported: true,
      changed: raw !== trimmed,
    };
  }

  // 1. Windows UNC Path detection: \\server\share\folder or //server/share/folder
  if (/^\\\\[^/\\]+|^[/]{2}[^/\\]+/.test(trimmed)) {
    const normalized = trimmed.replace(/\\/g, '/').replace(/^\/+/, '');
    const parts = normalized.split('/');
    const host = parts[0] || '';
    const remotePath = parts.length > 1 ? `/${parts.slice(1).join('/')}` : '/';
    return {
      raw,
      protocol: 'smb',
      host,
      username: null,
      password: null,
      port: 445,
      remotePath,
      warning: `Auto-detected SMB UNC share on ${host}:445 (${remotePath})`,
      feedback: `Auto-detected SMB UNC share on ${host}:445 (${remotePath})`,
      isSupported: true,
      changed: true,
    };
  }

  let working = trimmed;
  let protocol = currentProtocol;
  let explicitScheme = false;

  // 2. URI Scheme extraction: e.g. sftp://, https://, webdav://, ftps://, s3://, smb://
  const schemeMatch = working.match(/^([a-z][a-z0-9+.-]*):\/\//i);
  if (schemeMatch) {
    explicitScheme = true;
    const rawScheme = schemeMatch[1].toLowerCase();
    working = working.slice(schemeMatch[0].length);

    switch (rawScheme) {
      case 'ssh':
      case 'sftp':
        protocol = 'sftp';
        break;
      case 'webdav':
      case 'dav':
      case 'http':
        protocol = 'webdav-http';
        break;
      case 'webdavs':
      case 'davs':
      case 'https':
        protocol = 'webdav';
        break;
      case 'ftps':
      case 'ftp':
      case 's3':
        protocol = rawScheme;
        break;
      case 'smb':
      case 'cifs':
        return invalidResult('SMB shares are not supported.', raw);
      default:
        return invalidResult('This address scheme is not supported.', raw);
    }
  }

  // 3. Extract remote path (if any)
  let remotePath: string | null = null;
  const pathIndex = working.search(/[/?#]/);
  if (pathIndex !== -1) {
    const rawPath = working.slice(pathIndex);
    remotePath = rawPath.replace(/[?#].*$/, '') || '/';
    if (explicitScheme) remotePath = decodePercent(remotePath);
    working = working.slice(0, pathIndex);
  }

  // 4. Extract credentials: [username[:password]@]
  let username: string | null = null;
  let password: string | null = null;
  const atIndex = working.lastIndexOf('@');
  if (atIndex > 0) {
    const userPart = working.slice(0, atIndex).trim();
    working = working.slice(atIndex + 1);

    const colonIndex = userPart.indexOf(':');
    if (colonIndex !== -1) {
      try {
        username = decodeURIComponent(userPart.slice(0, colonIndex)).trim() || null;
        password = decodeURIComponent(userPart.slice(colonIndex + 1)) || null;
      } catch {
        username = userPart.slice(0, colonIndex).trim() || null;
        password = userPart.slice(colonIndex + 1) || null;
      }
    } else {
      try {
        username = decodeURIComponent(userPart).trim() || null;
      } catch {
        username = userPart.trim() || null;
      }
    }
  }

  working = working.trim();
  if (!working) {
    return invalidResult('Enter a valid hostname, IP, or connection endpoint.', raw);
  }

  // 5. Extract host and port
  let host = working;
  let port: number | null = null;

  if (host.startsWith('[')) {
    // Bracketed IPv6 address e.g. [2001:db8::1]:2222
    const closeIndex = host.indexOf(']');
    if (closeIndex === -1) {
      return invalidResult('Invalid IPv6 host syntax. Use bracketed IPv6 format like [::1]:22.', raw);
    }
    const ipv6 = host.slice(1, closeIndex).trim();
    const remainder = host.slice(closeIndex + 1).trim();
    if (!ipv6) {
      return invalidResult('Enter a valid IPv6 address or hostname.', raw);
    }
    if (remainder) {
      if (!remainder.startsWith(':') || !/^\d+$/.test(remainder.slice(1).trim())) {
        return invalidResult('Invalid port number in IPv6 endpoint.', raw);
      }
      port = Number(remainder.slice(1).trim());
    }
    host = ipv6;
  } else {
    // IPv4 or hostname
    const colonCount = (host.match(/:/g) || []).length;
    if (colonCount === 1) {
      const splitIndex = host.lastIndexOf(':');
      const maybeHost = host.slice(0, splitIndex).trim();
      const maybePort = host.slice(splitIndex + 1).trim();
      if (maybeHost && /^\d*$/.test(maybePort)) {
        host = maybeHost; // "user@host:/path" as scp writes it has no port
        port = maybePort ? Number(maybePort) : null;
      } else {
        return invalidResult('After the host and ":" comes a port number or a path that starts with "/".', raw);
      }
    } else if (colonCount > 1) {
      // Unbracketed IPv6 without port
      host = host.trim();
    }
  }

  if (port != null && (port < 1 || port > 65535)) {
    return invalidResult('The port must be between 1 and 65535.', raw);
  }

  host = trimBrackets(host.trim());
  if (!host || /[/?#]/.test(host) || /\s/.test(host)) {
    return invalidResult('Invalid host. Enter hostname only, or paste a valid connection endpoint.', raw);
  }

  // If port wasn't explicitly supplied, use protocol default
  if (explicitScheme && protocol === 'ftps' && port === 990) protocol = 'ftps-implicit';
  const effectivePort = port ?? (explicitScheme ? serverType(protocol).port : null);

  const changed = Boolean(
    raw !== host ||
    raw.trim() !== raw ||
    port != null ||
    username ||
    explicitScheme ||
    remotePath
  );

  const protoName = protocol.toUpperCase();
  const portStr = effectivePort ? `:${effectivePort}` : '';
  const userStr = username ? ` for ${username}` : '';
  const pathStr = remotePath ? ` -> ${remotePath}` : '';

  const warning = changed
    ? `Auto-detected ${protoName} target: ${host}${portStr}${userStr}${pathStr}`
    : '';

  return {
    raw,
    protocol,
    host,
    username,
    password,
    port: effectivePort,
    remotePath,
    warning,
    feedback: warning,
    isSupported: true,
    changed,
  };
}
