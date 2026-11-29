// Downloads the Windows FFmpeg (LGPL build: hardware H.264 encoders + Opus, no x264) that the
// installer bundles next to TelaShare.exe. Run once before building for Windows:
//   npm run fetch-ffmpeg
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const BUILD = 'ffmpeg-n8.1-latest-win64-lgpl-8.1';
const URL = `https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/${BUILD}.zip`;
const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const target = join(root, 'src-tauri', 'bin', 'ffmpeg-x86_64-pc-windows-msvc.exe');

if (existsSync(target) && !process.argv.includes('--force')) {
  console.log(`Já existe: ${target} (use --force para baixar de novo)`);
  process.exit(0);
}

const work = mkdtempSync(join(tmpdir(), 'telashare-ffmpeg-'));
try {
  console.log(`Baixando ${URL} …`);
  const res = await fetch(URL);
  if (!res.ok) throw new Error(`download falhou: HTTP ${res.status}`);
  const zip = join(work, 'ffmpeg.zip');
  writeFileSync(zip, Buffer.from(await res.arrayBuffer()));

  const inner = `${BUILD}/bin/ffmpeg.exe`;
  if (process.platform === 'win32') {
    execFileSync('tar', ['-xf', zip, '-C', work, inner], { stdio: 'inherit' }); // bsdtar reads zip
  } else {
    execFileSync('unzip', ['-q', zip, inner, '-d', work], { stdio: 'inherit' });
  }
  mkdirSync(dirname(target), { recursive: true });
  renameSync(join(work, inner), target);
  console.log(`Pronto: ${target}`);
} finally {
  rmSync(work, { recursive: true, force: true });
}
