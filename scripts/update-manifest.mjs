import { readFile, readdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

const [directory, repository, tag] = process.argv.slice(2);
if (!directory || !/^[\w.-]+\/[\w.-]+$/.test(repository ?? '')
    || !/^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(tag ?? '')) {
  throw new Error('Usage: node scripts/update-manifest.mjs <asset-directory> <owner/repository> <version-tag>');
}

const files = await readdir(directory);
async function platform(suffix) {
  const matches = files.filter(file => file.endsWith(suffix));
  if (matches.length !== 1) throw new Error(`Expected one ${suffix} update package.`);
  const [filename] = matches;
  const signature = (await readFile(join(directory, `${filename}.sig`), 'utf8')).trim();
  if (!signature) throw new Error(`Missing signature for ${filename}.`);
  return {
    signature,
    url: `https://github.com/${repository}/releases/download/${tag}/${encodeURIComponent(filename)}`,
  };
}

const [macos, windows] = await Promise.all([platform('.app.tar.gz'), platform('.exe')]);
await writeFile(join(directory, 'latest.json'), JSON.stringify({
  version: tag.slice(1),
  platforms: {
    'darwin-aarch64': macos,
    'darwin-x86_64': macos,
    'windows-x86_64': windows,
  },
}, null, 2) + '\n');
