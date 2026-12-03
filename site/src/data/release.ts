// The latest Weft release, asked of GitHub each time the site builds, so the version, links and sizes
// follow a new tag with no file in git. A build fails when GitHub does not answer. The dev server
// falls back to the last answer, kept in node_modules/.cache, so it still starts offline. Set
// GITHUB_TOKEN (Actions does) to lift the limit of 60 unauthenticated requests an hour.
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { dirname, join } from 'node:path';

export interface Release {
  version: string;
  tag: string;
  /** File name to size in bytes. */
  assets: Record<string, number>;
}

const API = 'https://api.github.com/repos/lukad/weft/releases/latest';
const CACHE = join(process.cwd(), 'node_modules/.cache/weft-site/release.json');

async function latest(): Promise<Release> {
  const token = process.env.GITHUB_TOKEN;
  const res = await fetch(API, {
    headers: {
      accept: 'application/vnd.github+json',
      'user-agent': 'weft-site',
      ...(token ? { authorization: `Bearer ${token}` } : {}),
    },
    signal: AbortSignal.timeout(15_000),
  });
  if (!res.ok) throw new Error(`GitHub answered ${res.status} for the latest Weft release`);
  const rel = (await res.json()) as { tag_name: string; assets: { name: string; size: number }[] };
  return {
    version: rel.tag_name.replace(/^v/, ''),
    tag: rel.tag_name,
    assets: Object.fromEntries(rel.assets.map((a) => [a.name, a.size])),
  };
}

async function load(): Promise<Release> {
  try {
    const rel = await latest();
    await mkdir(dirname(CACHE), { recursive: true });
    await writeFile(CACHE, JSON.stringify(rel, null, 2));
    return rel;
  } catch (err) {
    if (!import.meta.env.DEV) throw err;
    const cached = await readFile(CACHE, 'utf8').catch(() => {
      throw err;
    });
    console.warn(`[weft-site] ${(err as Error).message}, using the release from the last fetch`);
    return JSON.parse(cached) as Release;
  }
}

export const release = await load();
