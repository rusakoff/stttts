import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

const version = '0.13.17';
const output = new URL('../src-tauri/target/windows-helper/', import.meta.url);

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

async function verifiedFile(name, url, checksum) {
  const path = new URL(name, output);
  const cached = await readFile(path).catch(error => {
    if (error.code !== 'ENOENT') throw error;
  });
  if (cached && sha256(cached) === checksum) return;
  const response = await fetch(url, { signal: AbortSignal.timeout(120_000) });
  if (!response.ok) throw new Error(`Could not download ${name} (HTTP ${response.status})`);
  const bytes = Buffer.from(await response.arrayBuffer());
  if (sha256(bytes) !== checksum) throw new Error(`Checksum mismatch for ${name}`);
  await writeFile(path, bytes);
}

await mkdir(output, { recursive: true });
const windowsArchive = 'uv-x86_64-pc-windows-msvc.zip';
const uv = new URL('uv.exe', output);
const exeChecksum = '88e1da56b980e1b03661779904ef6f4f8a4626f8efe02545322ca272cff74014';
const executable = await readFile(uv).catch(error => {
  if (error.code !== 'ENOENT') throw error;
});
if (!executable || sha256(executable) !== exeChecksum) {
  await verifiedFile(
    'uv.zip',
    `https://github.com/astral-sh/uv/releases/download/${version}/${windowsArchive}`,
    '36f0b1614657755db8782842a627bc56f293a6275cfc5d14fa2d62b215646a55',
  );
  const extraction = spawnSync(
    'tar',
    ['-xf', fileURLToPath(new URL('uv.zip', output)), '-C', fileURLToPath(output), 'uv.exe'],
    { stdio: 'inherit' },
  );
  if (extraction.error) throw extraction.error;
  if (extraction.status !== 0 || sha256(await readFile(uv)) !== exeChecksum) {
    throw new Error('Could not extract the verified uv.exe');
  }
}

const licenses = `https://raw.githubusercontent.com/astral-sh/uv/${version}`;
await Promise.all([
  verifiedFile('uv-LICENSE-APACHE', `${licenses}/LICENSE-APACHE`, 'c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4'),
  verifiedFile('uv-LICENSE-MIT', `${licenses}/LICENSE-MIT`, '1cc45f0d9906624c92d834f7890c75f1f6fc6e5216743a8a26cb089dd0ca72b3'),
]);
console.log(`Verified uv ${version} for Windows x64`);
