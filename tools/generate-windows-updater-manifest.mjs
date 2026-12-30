import fs from 'node:fs';
import path from 'node:path';

const cwd = process.cwd();

function readJson(filePath) {
  return JSON.parse(fs.readFileSync(filePath, 'utf8'));
}

function parseArgs(argv) {
  const args = {};
  for (let index = 0; index < argv.length; index += 1) {
    const current = argv[index];
    if (!current.startsWith('--')) continue;
    const key = current.slice(2);
    const next = argv[index + 1];
    if (!next || next.startsWith('--')) {
      args[key] = true;
      continue;
    }
    args[key] = next;
    index += 1;
  }
  return args;
}

function required(value, message) {
  if (!value) {
    throw new Error(message);
  }
  return value;
}

function detectLatestInstaller(bundleDir) {
  const entries = fs
    .readdirSync(bundleDir, { withFileTypes: true })
    .filter((entry) => entry.isFile() && entry.name.toLowerCase().endsWith('.exe') && !entry.name.toLowerCase().endsWith('.exe.sig'))
    .map((entry) => {
      const fullPath = path.join(bundleDir, entry.name);
      return {
        name: entry.name,
        fullPath,
        mtimeMs: fs.statSync(fullPath).mtimeMs,
      };
    })
    .sort((left, right) => right.mtimeMs - left.mtimeMs);

  return entries[0] || null;
}

function normalizeBaseUrl(baseUrl) {
  return baseUrl.replace(/\/+$/, '');
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  const root = args.root ? path.resolve(cwd, args.root) : cwd;
  const tauriConfigPath = path.join(root, 'frontend', 'src-tauri', 'tauri.conf.json');
  const tauriConfig = readJson(tauriConfigPath);
  const version = args.version || tauriConfig.version;
  const bundleDir = args.bundleDir
    ? path.resolve(root, args.bundleDir)
    : path.join(root, 'frontend', 'src-tauri', 'target', 'release', 'bundle', 'nsis');
  const portableDir = path.join(root, 'frontend', 'src-tauri', 'target', 'release', 'bundle', 'portable');

  const installer = detectLatestInstaller(bundleDir);
  const portable = fs.existsSync(portableDir) ? detectLatestInstaller(portableDir) : null;

  if (!installer) {
    throw new Error(`No NSIS installer .exe was found in ${bundleDir}`);
  }

  const signaturePath = `${installer.fullPath}.sig`;
  if (!fs.existsSync(signaturePath)) {
    throw new Error(`Missing updater signature file: ${signaturePath}`);
  }

  const baseUrl = normalizeBaseUrl(required(
    args.baseUrl,
    'Missing --baseUrl. Example: node tools/generate-windows-updater-manifest.mjs --baseUrl https://downloads.example.com/firesend',
  ));

  const notes = args.notesFile
    ? fs.readFileSync(path.resolve(root, args.notesFile), 'utf8').trim()
    : (args.notes || `FireSend Desktop ${version}`);
  const pubDate = args.pubDate || new Date().toISOString();

  const writeManifest = (targetExe, manifestName) => {
    if (!targetExe) return;
    const signaturePath = `${targetExe.fullPath}.sig`;
    if (!fs.existsSync(signaturePath)) {
      console.warn(`Missing updater signature file for ${targetExe.name}: ${signaturePath}. Skipping manifest.`);
      return;
    }
    const manifest = {
      version,
      notes,
      pub_date: pubDate,
      platforms: {
        'windows-x86_64': {
          signature: fs.readFileSync(signaturePath, 'utf8').trim(),
          url: `${baseUrl}/${encodeURIComponent(targetExe.name)}`,
        },
      },
    };
    const outputPath = path.join(bundleDir, manifestName);
    fs.mkdirSync(path.dirname(outputPath), { recursive: true });
    fs.writeFileSync(outputPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
    console.log(`Wrote updater manifest: ${outputPath}`);
    console.log(`  Target: ${targetExe.fullPath}`);
  };

  writeManifest(installer, args.output ? path.basename(args.output) : 'latest.json');
  writeManifest(portable, 'latest-portable.json');
}

try {
  main();
} catch (error) {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
}
