import { spawn } from 'node:child_process';
import { copyFile, mkdir, readFile, readdir, realpath, rm } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '../..');
const extra = process.argv.slice(2);
const destinationOption = extra.indexOf('--assets-dir');
const source = destinationOption >= 0 ? resolve(root, extra[destinationOption + 1]) : resolve(root, 'src-tauri/resources/ocr');

const args = ['run', '--manifest-path', 'src-tauri/Cargo.toml', '--example', 'ocr_probe', '--',
  'prepare', ...extra];
const code = await new Promise((accept, reject) => {
  const child = spawn('cargo', args, { cwd: root, stdio: 'inherit', windowsHide: true });
  child.on('error', reject);
  child.on('exit', (code) => accept(code ?? 1));
});
if (code !== 0) process.exit(code);

// Stage a strict whitelist of verified pure-ONNX models, dictionary and notices.
// No external C/C++ runtime binaries, caches, or partial downloads are bundled.
const manifest = JSON.parse(await readFile(resolve(root, 'src-tauri/resources/ocr/manifest.json'), 'utf8'));
const bundle = resolve(root, 'src-tauri/resources/ocr-bundle');
await mkdir(bundle, { recursive: true });
if ((await realpath(bundle)).toLowerCase() !== bundle.toLowerCase()) throw new Error('OCR bundle directory must not be a symbolic link');
for (const entry of await readdir(bundle, { withFileTypes: true })) {
  if (entry.name === 'README.md') continue;
  const target = resolve(bundle, entry.name);
  if (dirname(target) !== bundle) throw new Error('Invalid OCR staging path');
  await rm(target, { recursive: true, force: true });
}
const sourcePack = join(source, manifest.id);
const destinationPack = join(bundle, manifest.id);
await mkdir(join(destinationPack, 'licenses'), { recursive: true });
const files = [...manifest.models, manifest.character_dict].map(file => file.name);
for (const file of [...files, 'NOTICE.md', 'manifest.json']) {
  await copyFile(join(sourcePack, file), join(destinationPack, file));
}
for (const file of await readdir(join(root, 'src-tauri/resources/ocr/licenses'))) {
  await copyFile(join(sourcePack, 'licenses', file), join(destinationPack, 'licenses', file));
}
console.log(`OCR bundle prepared (pure-Rust RTen, platform-independent): ${manifest.id}`);
