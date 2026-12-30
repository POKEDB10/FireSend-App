import { cp, copyFile, mkdir, readFile, readdir, rm, stat } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { spawn } from 'node:child_process';

const repoRoot = path.resolve(import.meta.dirname, '..');
const frontendDir = path.join(repoRoot, 'frontend');
const tauriDir = path.join(frontendDir, 'src-tauri');
const tauriConfigPath = path.join(tauriDir, 'tauri.conf.json');
const cargoTomlPath = path.join(tauriDir, 'Cargo.toml');
const portableConfigPath = path.join(tauriDir, 'tauri.portable-webview.conf.json');
const runtimeOutputDir = path.join(tauriDir, '.webview2-fixed-runtime');
const targetDir = path.join(tauriDir, 'target-portable-webview');
const releaseDir = path.join(targetDir, 'release');
const portableBundleRoot = path.join(releaseDir, 'bundle', 'portable-webview');

function mapArch(arch) {
  if (arch === 'x64') return 'x64';
  if (arch === 'arm64') return 'arm64';
  return arch;
}

function compareVersionNames(left, right) {
  const leftParts = left.split('.').map((value) => Number.parseInt(value, 10) || 0);
  const rightParts = right.split('.').map((value) => Number.parseInt(value, 10) || 0);
  const length = Math.max(leftParts.length, rightParts.length);
  for (let index = 0; index < length; index += 1) {
    const delta = (leftParts[index] || 0) - (rightParts[index] || 0);
    if (delta !== 0) {
      return delta;
    }
  }
  return 0;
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

async function findInstalledRuntimeVersionDir() {
  const candidateRoots = [
    path.join(process.env['ProgramFiles(x86)'] || '', 'Microsoft', 'EdgeWebView', 'Application'),
    path.join(process.env.ProgramFiles || '', 'Microsoft', 'EdgeWebView', 'Application'),
  ].filter(Boolean);

  for (const root of candidateRoots) {
    try {
      const entries = await readdir(root, { withFileTypes: true });
      const versions = entries
        .filter((entry) => entry.isDirectory() && /^\d+\.\d+\.\d+\.\d+$/.test(entry.name))
        .map((entry) => entry.name)
        .sort(compareVersionNames);
      if (versions.length > 0) {
        return path.join(root, versions.at(-1));
      }
    } catch {
      // keep checking other locations
    }
  }

  throw new Error(
    'Could not find an installed Microsoft Edge WebView2 runtime. Build the normal setup.exe or install WebView2 first.',
  );
}

async function resolveRuntimeSourceDir() {
  const configuredPath = process.env.FIRESEND_WEBVIEW2_RUNTIME_DIR?.trim();
  if (configuredPath) {
    const resolvedPath = path.resolve(configuredPath);
    await stat(resolvedPath);
    return {
      source: 'env',
      path: resolvedPath,
    };
  }

  return {
    source: 'installed',
    path: await findInstalledRuntimeVersionDir(),
  };
}

async function copyDirectoryContents(sourceDir, targetDirPath) {
  await rm(targetDirPath, { recursive: true, force: true });
  await mkdir(targetDirPath, { recursive: true });
  const entries = await readdir(sourceDir, { withFileTypes: true });
  for (const entry of entries) {
    await cp(path.join(sourceDir, entry.name), path.join(targetDirPath, entry.name), {
      recursive: true,
      force: true,
    });
  }
}

function runBuild() {
  return new Promise((resolve, reject) => {
    const configPath = path.relative(frontendDir, portableConfigPath);
    const command = process.platform === 'win32' ? 'cmd.exe' : 'npm';
    const args =
      process.platform === 'win32'
        ? ['/d', '/s', '/c', `npm run tauri -- build -c ${configPath}`]
        : ['run', 'tauri', '--', 'build', '-c', configPath];
    const child = spawn(command, args, {
      cwd: frontendDir,
      stdio: 'inherit',
      env: {
        ...process.env,
        CARGO_TARGET_DIR: targetDir,
      },
    });

    child.on('exit', (code) => {
      if ((code ?? 1) === 0) {
        resolve();
      } else {
        reject(new Error(`Portable WebView build exited with code ${code ?? 1}.`));
      }
    });
    child.on('error', reject);
  });
}

async function preparePortableBundle() {
  const tauriConfig = await readJson(tauriConfigPath);
  const productName = tauriConfig.productName || 'FireSend Desktop';
  const version = tauriConfig.version || '0.0.0';
  const binaryName = await readCargoBinaryName();
  const sourceExe = path.join(releaseDir, `${binaryName}.exe`);
  const updaterConfig = path.join(releaseDir, 'updater-config.json');
  const sourceRuntime = path.join(releaseDir, '.webview2-fixed-runtime');

  await stat(sourceExe);
  await stat(updaterConfig);
  await stat(sourceRuntime);

  const bundleDir = path.join(
    portableBundleRoot,
    `${productName}_${version}_${mapArch(process.arch)}-portable-with-webview`,
  );
  const portableExeName = `${productName}_${version}_${mapArch(process.arch)}-portable.exe`;

  await rm(bundleDir, { recursive: true, force: true });
  await mkdir(bundleDir, { recursive: true });
  await copyFile(sourceExe, path.join(bundleDir, portableExeName));
  await copyFile(updaterConfig, path.join(bundleDir, 'updater-config.json'));
  await cp(sourceRuntime, path.join(bundleDir, '.webview2-fixed-runtime'), {
    recursive: true,
    force: true,
  });

  if (!process.env.TAURI_SIGNING_PRIVATE_KEY) {
    console.log('[portable-webview] Skipping portable exe signing (TAURI_SIGNING_PRIVATE_KEY not set).');
    console.log(`[portable-webview] Wrote ${bundleDir}`);
    return;
  }

  const { spawn } = await import('node:child_process');
  const command = process.platform === 'win32' ? 'cmd.exe' : 'npm';
  const args = process.platform === 'win32'
    ? ['/d', '/s', '/c', `npm run tauri -- signer sign "${path.join(bundleDir, portableExeName)}"`]
    : ['run', 'tauri', '--', 'signer', 'sign', path.join(bundleDir, portableExeName)];
  
  await new Promise((resolve, reject) => {
    const child = spawn(command, args, { cwd: path.join(repoRoot, 'frontend'), stdio: 'inherit' });
    child.on('exit', code => code === 0 ? resolve() : reject(new Error(`Signer failed with code ${code}`)));
    child.on('error', reject);
  });

  console.log(`[portable-webview] Wrote and signed ${bundleDir}`);
}

async function main() {
  if (process.platform !== 'win32') {
    console.log('[portable-webview] Skipping portable WebView bundle on non-Windows platform.');
    return;
  }

  await stat(portableConfigPath);
  const runtimeSource = await resolveRuntimeSourceDir();
  if (runtimeSource.source === 'env') {
    console.log(`[portable-webview] Using custom WebView2 runtime from ${runtimeSource.path}`);
  } else {
    console.log(`[portable-webview] Using installed WebView2 runtime from ${runtimeSource.path}`);
    console.log(
      '[portable-webview] Tip: set FIRESEND_WEBVIEW2_RUNTIME_DIR to an extracted fixed-runtime folder if you want a smaller portable bundle.',
    );
  }
  await copyDirectoryContents(runtimeSource.path, runtimeOutputDir);
  console.log(`[portable-webview] Prepared ${runtimeOutputDir}`);
  await runBuild();
  await preparePortableBundle();
}

main().catch((error) => {
  console.error('[portable-webview] Failed:', error);
  process.exitCode = 1;
});
