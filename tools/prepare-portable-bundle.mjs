import { copyFile, mkdir, readFile, rm, stat } from 'node:fs/promises';
import path from 'node:path';

const repoRoot = path.resolve(import.meta.dirname, '..');
const tauriConfigPath = path.join(repoRoot, 'frontend', 'src-tauri', 'tauri.conf.json');
const cargoTomlPath = path.join(repoRoot, 'frontend', 'src-tauri', 'Cargo.toml');
const releaseDir = path.join(repoRoot, 'frontend', 'src-tauri', 'target', 'release');
const portableDir = path.join(releaseDir, 'bundle', 'portable');

function mapArch(arch) {
  if (arch === 'x64') return 'x64';
  if (arch === 'arm64') return 'arm64';
  return arch;
}

async function readJson(filePath) {
  return JSON.parse(await readFile(filePath, 'utf8'));
}

async function readCargoBinaryName() {
  const contents = await readFile(cargoTomlPath, 'utf8');
  const match = contents.match(/^\s*name\s*=\s*"([^"]+)"/m);
  if (!match) {
    throw new Error('Could not determine Cargo binary name.');
  }
  return match[1];
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

const WINDOWS_LOCK_CODES = new Set(['EBUSY', 'EPERM', 'EACCES']);

function formatBuildStamp(date = new Date()) {
  const yyyy = date.getFullYear();
  const mm = String(date.getMonth() + 1).padStart(2, '0');
  const dd = String(date.getDate()).padStart(2, '0');
  const hh = String(date.getHours()).padStart(2, '0');
  const mi = String(date.getMinutes()).padStart(2, '0');
  const ss = String(date.getSeconds()).padStart(2, '0');
  return `${yyyy}${mm}${dd}-${hh}${mi}${ss}`;
}

async function copyFileWithRetry(sourcePath, destinationPath, {
  attempts = 12,
  delayMs = 750,
  maxDelayMs = delayMs,
} = {}) {
  let lastError = null;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      await copyFile(sourcePath, destinationPath);
      return;
    } catch (error) {
      lastError = error;
      if (!WINDOWS_LOCK_CODES.has(error?.code) || attempt === attempts) {
        throw error;
      }
      const currentDelay = Math.min(delayMs * attempt, maxDelayMs);
      await sleep(currentDelay);
    }
  }
  throw lastError;
}

async function main() {
  if (process.platform !== 'win32') {
    console.log('[portable] Skipping portable Windows bundle on non-Windows platform.');
    return;
  }

  const tauriConfig = await readJson(tauriConfigPath);
  const productName = tauriConfig.productName || 'FireSend Desktop';
  const version = tauriConfig.version || '0.0.0';
  const binaryName = await readCargoBinaryName();
  let effectiveReleaseDir = releaseDir;
  const msvcDir = path.join(repoRoot, 'frontend', 'src-tauri', 'target', 'x86_64-pc-windows-msvc', 'release');
  try {
    await stat(path.join(msvcDir, `${binaryName}.exe`));
    effectiveReleaseDir = msvcDir;
  } catch {}
  const sourceExe = path.join(effectiveReleaseDir, `${binaryName}.exe`);
  await stat(sourceExe);

  const effectivePortableDir = path.join(effectiveReleaseDir, 'bundle', 'portable');
  await mkdir(effectivePortableDir, { recursive: true });
  const portableName = `${productName}_${version}_${mapArch(process.arch)}-portable.exe`;
  const portablePath = path.join(effectivePortableDir, portableName);
  const stampedPortablePath = path.join(
    effectivePortableDir,
    `${productName}_${version}_${mapArch(process.arch)}-portable-${formatBuildStamp()}.exe`,
  );
  try {
    // Tauri / NSIS / Defender often hold a short-lived lock on the exe right after build.
    console.log('[portable] Waiting for Windows to release the release exe (a few seconds)...');
    await sleep(4000);
    await copyFileWithRetry(sourceExe, stampedPortablePath, {
      attempts: 75,
      delayMs: 1000,
      maxDelayMs: 4000,
    });
    console.log(`[portable] Wrote ${stampedPortablePath}`);

    let finalPortablePath = stampedPortablePath;
    try {
      await rm(portablePath, { force: true });
      await copyFile(stampedPortablePath, portablePath);
      finalPortablePath = portablePath;
      await rm(stampedPortablePath, { force: true });
      console.log(`[portable] Updated stable portable bundle ${portablePath}`);
    } catch (error) {
      if (!WINDOWS_LOCK_CODES.has(error?.code)) {
        throw error;
      }
      console.warn(
        `[portable] Stable portable filename is locked (${error?.code}); keeping fresh portable build at:\n`
          + `  ${stampedPortablePath}\n`
          + '  The installer build is fine. Close anything using the old portable exe if you want the stable filename refreshed.',
      );
    }

    if (!process.env.TAURI_SIGNING_PRIVATE_KEY) {
      console.log('[portable] Skipping portable exe signing (TAURI_SIGNING_PRIVATE_KEY not set).');
      return;
    }

    const { spawn } = await import('node:child_process');
    const command = process.platform === 'win32' ? 'cmd.exe' : 'npm';
    const args = process.platform === 'win32'
      ? ['/d', '/s', '/c', `npm run tauri -- signer sign -i "${finalPortablePath}"`]
      : ['run', 'tauri', '--', 'signer', 'sign', '-i', finalPortablePath];

    await new Promise((resolve, reject) => {
      const child = spawn(command, args, { cwd: path.join(repoRoot, 'frontend'), stdio: 'inherit' });
      child.on('exit', code => code === 0 ? resolve() : reject(new Error(`Signer failed with code ${code}`)));
      child.on('error', reject);
    });
    console.log(`[portable] Signed ${finalPortablePath}`);
  } catch (error) {
    if (WINDOWS_LOCK_CODES.has(error?.code)) {
      console.warn(
        `[portable] Could not copy portable exe source: file is still locked (${error?.code}).\n`
          + '  Common causes: Windows Defender or another program is still holding the freshly built release exe.\n'
          + '  Fix: wait a little longer, then from repo root run:\n'
          + '    node tools/prepare-portable-bundle.mjs\n'
          + '  (NSIS installer output is unaffected.)',
      );
      return;
    }
    throw error;
  }
}

main().catch((error) => {
  console.error('[portable] Failed to prepare portable bundle:', error);
  process.exitCode = 1;
});
