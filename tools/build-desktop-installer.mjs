#!/usr/bin/env node
// Cross-platform desktop installer build.
//
// Replaces the old `desktop:build` shell line which used cmd.exe-only
// `set "VAR=val" && ...` syntax. This Node launcher:
//   - On Windows only, points OPENSSL_SRC_PERL/PERL at Strawberry Perl so the
//     vendored OpenSSL build (pulled in by ssh2) can run. These were previously
//     hardcoded in frontend/src-tauri/.cargo/config.toml, which broke non-Windows
//     hosts. On Linux/macOS perl is already on PATH and these are left unset.
//   - Runs `tauri build -c <config>`, then the portable-bundle step. The release profile is the one in Cargo.toml.
//
// Usage:
//   node build-desktop-installer.mjs                  # default config (installer)
//   node build-desktop-installer.mjs --config foo.json
//
// The config path is resolved relative to frontend/src-tauri/ to match the
// historical `tauri build -c src-tauri/tauri.installer.conf.json` invocation.

import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { dirname, join, resolve, basename } from 'node:path';
import { existsSync } from 'node:fs';
import { hideBuildPaths } from './hide-build-paths.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const root = dirname(here);
const frontend = join(root, 'frontend');

// Parse --config <path>. Linux default: none, so tauri.linux.conf.json's deb/rpm/AppImage targets apply
// (tauri.installer.conf.json would override them with nsis).
let configArg = process.platform === 'linux' ? null : 'tauri.installer.conf.json';
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i += 1) {
  if (argv[i] === '--config' && argv[i + 1]) {
    configArg = argv[i + 1];
    i += 1;
  }
}
const configFlag = `-c src-tauri/${configArg}`;

// Env for the tauri build process.
const env = hideBuildPaths(process.env);

// Prepend Node directory to PATH so child processes use the same Node environment.
const nodeDir = dirname(process.execPath);
env.PATH = nodeDir + (process.platform === 'win32' ? ';' : ':') + (env.PATH || '');

// Windows-only: Configure toolchain and prebuilt OpenSSL environment.
if (process.platform === 'win32') {
  // Repo-local toolchain only when the checkout has one; otherwise rustup's own default (%USERPROFILE%) applies.
  if (!env.CARGO_HOME && existsSync(join(root, '.cargo', 'bin'))) env.CARGO_HOME = join(root, '.cargo');
  if (!env.RUSTUP_HOME && existsSync(join(root, '.rustup', 'settings.toml'))) env.RUSTUP_HOME = join(root, '.rustup');
  if (!env.CURVE25519_DALEK_BACKEND) env.CURVE25519_DALEK_BACKEND = 'serial';
  // With OPENSSL_DIR a ready OpenSSL is used, otherwise cargo builds one (needs Perl).
  if (env.OPENSSL_DIR) {
    if (!env.OPENSSL_NO_VENDOR) env.OPENSSL_NO_VENDOR = '1';
    if (!env.OPENSSL_STATIC) env.OPENSSL_STATIC = '1';
  }
  const cargoBin = join(root, '.cargo', 'bin');
  const sysRoot = env.SystemRoot || env.windir || 'C:\\Windows';
  const sys32 = `${sysRoot}\\System32`;
  const winPs = `${sysRoot}\\System32\\WindowsPowerShell\\v1.0`;
  env.PATH = `${cargoBin};${sys32};${sysRoot};${winPs};${env.PATH || ''}`;
} else if (process.platform === 'linux') {
  // Link the system OpenSSL (the packages depend on libssl3 / openssl-libs) instead of the vendored copy.
  if (!env.OPENSSL_NO_VENDOR) env.OPENSSL_NO_VENDOR = '1';
}

function run(cmd, args, label) {
  console.log(`\n[${label}] ${cmd} ${args.join(' ')}`);
  const result = spawnSync(cmd, args, { cwd: frontend, env, stdio: 'inherit' });
  if (result.error) {
    console.error(`[${label}] failed to launch:`, result.error.message);
    process.exit(1);
  }
  if (result.status !== 0) {
    console.error(`[${label}] exited with code ${result.status}`);
    process.exit(result.status ?? 1);
  }
}

// Determine node executable to use for child scripts and tauri CLI.
// We must ensure the binary name matches node/nodejs/bun/electron so that
// @tauri-apps/cli/tauri.js correctly recognizes it and doesn't prepend the binary name to args.
let nodeExe = 'node';
if (process.platform === 'win32') {
  if (existsSync('C:\\Program Files\\nodejs\\node.exe')) {
    nodeExe = 'C:\\Program Files\\nodejs\\node.exe';
  } else if (existsSync('C:\\Program Files (x86)\\nodejs\\node.exe')) {
    nodeExe = 'C:\\Program Files (x86)\\nodejs\\node.exe';
  } else if (basename(process.execPath).toLowerCase().includes('node')) {
    nodeExe = process.execPath;
  }
} else if (basename(process.execPath).toLowerCase().includes('node')) {
  nodeExe = process.execPath;
}

// 1. Tauri build with the chosen config (using local tauri CLI entrypoint).
const tauriCli = resolve(frontend, 'node_modules', '@tauri-apps', 'cli', 'tauri.js');
const tauriArgs = [tauriCli, 'build'];
if (process.platform === 'win32') {
  tauriArgs.push('--target', 'x86_64-pc-windows-msvc');
}
if (configArg) tauriArgs.push('-c', `src-tauri/${configArg}`);
run(nodeExe, tauriArgs, configArg ? `tauri build -c src-tauri/${configArg}` : 'tauri build');

// 3. Portable bundle post-process (Node, cross-platform).
run(nodeExe, [resolve(here, 'prepare-portable-bundle.mjs')], 'prepare-portable-bundle');
