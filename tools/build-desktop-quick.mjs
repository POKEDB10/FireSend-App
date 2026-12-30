import path from 'node:path';
import process from 'node:process';
import { spawn } from 'node:child_process';

const repoRoot = path.resolve(import.meta.dirname, '..');
const frontendDir = path.join(repoRoot, 'frontend');

function sanitizeEnv(input) {
  const out = {};
  for (const [key, value] of Object.entries(input || {})) {
    if (!key || key.startsWith('=')) continue;
    out[key] = value;
  }
  return out;
}

function run(commandText, { cwd = frontendDir, env = process.env } = {}) {
  const isWin = process.platform === 'win32';
  const command = isWin ? (process.env.ComSpec || 'cmd.exe') : 'sh';
  const args = isWin ? ['/d', '/s', '/c', commandText] : ['-lc', commandText];
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, {
      cwd,
      env: sanitizeEnv(env),
      stdio: 'inherit',
      shell: false,
    });
    child.on('error', reject);
    child.on('exit', (code) => {
      if ((code ?? 1) === 0) resolve();
      else reject(new Error(`${command} ${args.join(' ')} failed with code ${code ?? 1}`));
    });
  });
}

async function main() {
  const env = {
    ...process.env,
    CARGO_PROFILE_RELEASE_INCREMENTAL: 'true',
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS: '16',
    CARGO_PROFILE_RELEASE_LTO: 'false',
  };

  console.log('[desktop:build:quick] Building desktop shell...');
  await run('npm run build:desktop-shell', { env });

  console.log('[desktop:build:quick] Building Tauri app without installers...');
  await run('npm run tauri -- build --no-bundle -c src-tauri/tauri.installer.conf.json -c src-tauri/tauri.quick.conf.json', { env });

  console.log('[desktop:build:quick] Preparing portable exe...');
  await run('node tools/prepare-portable-bundle.mjs', { cwd: repoRoot, env });
}

main().catch((error) => {
  console.error('[desktop:build:quick] Failed:', error?.message || error);
  process.exitCode = 1;
});
