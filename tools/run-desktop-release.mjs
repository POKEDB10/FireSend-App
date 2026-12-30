import { spawn } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { hideBuildPaths } from './hide-build-paths.mjs';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const frontendDir = path.join(__dirname, '..', 'frontend');
const hasSigningKey = Boolean(process.env.TAURI_SIGNING_PRIVATE_KEY?.trim());
const tauriConfig = hasSigningKey
  ? 'src-tauri/tauri.release.conf.json'
  : 'src-tauri/tauri.release.local.conf.json';

if (!hasSigningKey) {
  console.log('No TAURI_SIGNING_PRIVATE_KEY found. Building unsigned release without updater artifacts.');
}

const command = process.platform === 'win32' ? 'cmd.exe' : 'npm';
const script = [
  `tauri build -c ${tauriConfig}`,
  'node ../tools/prepare-portable-bundle.mjs',
].join(' && ');

const args = process.platform === 'win32'
  ? ['/d', '/s', '/c', script]
  : ['run', script];

const child = spawn(command, args, {
  cwd: frontendDir,
  stdio: 'inherit',
  env: hideBuildPaths(process.env),
});

child.on('exit', (code) => {
  process.exit(code ?? 0);
});

child.on('error', (error) => {
  console.error(error);
  process.exit(1);
});
