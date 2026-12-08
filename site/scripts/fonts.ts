// Writes the page's fonts, src/fonts/geist.woff2 and geist-mono.woff2, from the variable Geist and Geist
// Mono of google/fonts: only the characters in CHARS and the weights the page uses, as WOFF2. It needs
// HarfBuzz's hb-subset (brew install harfbuzz). Run it again after a change to CHARS:
//   bun scripts/fonts.ts          # download, subset and write the fonts
//   bun scripts/fonts.ts check    # after a build, fail when a page shows a character the fonts lack
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { brotliCompressSync, constants } from 'node:zlib';

/** Printable ASCII and the few other characters the copy uses. */
const CHARS = String.fromCharCode(...Array.from({ length: 95 }, (_, i) => 32 + i)) + ' ©·…›‘’“”µ';
/** Left to the system font on purpose. Google Fonts never served these from Geist either. */
const FALLBACK = '→⌄✓';

const RAW = 'https://raw.githubusercontent.com/google/fonts';
const FONTS = [
  {
    out: 'geist.woff2',
    url: `${RAW}/0d11d80dc5c949c0c8e6157fd18d79d6f786c334/ofl/geist/Geist%5Bwght%5D.ttf`,
    sha256: '73894e0448cae90a92b6c2f8732b7bb9acb7b94c418bff559dad4a18e1de9659',
    wght: '400:700',
  },
  {
    out: 'geist-mono.woff2',
    url: `${RAW}/48177d4aa431916eb111dd0c75a44bda435a71af/ofl/geistmono/GeistMono%5Bwght%5D.ttf`,
    sha256: 'd00e590b8eb3a59acc329b2d044fd143ae935090b7da33199ebee27cc7de8196',
    wght: '400:500',
  },
];

/** The subset as TrueType: tabular figures on top of HarfBuzz's default features, and the copyright
 *  and licence names the OFL asks each copy to carry. */
async function subset(font: (typeof FONTS)[number], tmp: string): Promise<Buffer> {
  const res = await fetch(font.url);
  if (!res.ok) throw new Error(`${font.url} answered ${res.status}`);
  const ttf = Buffer.from(await res.arrayBuffer());
  const sum = createHash('sha256').update(ttf).digest('hex');
  if (sum !== font.sha256) throw new Error(`${font.url} has sha256 ${sum}, not the one pinned here`);
  const src = join(tmp, 'in.ttf');
  const dst = join(tmp, 'out.ttf');
  await writeFile(src, ttf);
  const unicodes = [...CHARS].map((c) => c.codePointAt(0)!.toString(16)).join(',');
  execFileSync('hb-subset', [
    `--font-file=${src}`,
    `--output-file=${dst}`,
    `--unicodes=${unicodes}`,
    `--instance=wght=${font.wght}`,
    '--layout-features+=tnum',
    '--name-IDs+=13,14',
  ]);
  return readFile(dst);
}

// The tags WOFF2 numbers 0 to 62 (https://www.w3.org/TR/WOFF2/#table_dir_format)
const KNOWN = [
  'cmap', 'head', 'hhea', 'hmtx', 'maxp', 'name', 'OS/2', 'post', 'cvt ', 'fpgm', 'glyf', 'loca', 'prep',
  'CFF ', 'VORG', 'EBDT', 'EBLC', 'gasp', 'hdmx', 'kern', 'LTSH', 'PCLT', 'VDMX', 'vhea', 'vmtx', 'BASE',
  'GDEF', 'GPOS', 'GSUB', 'EBSC', 'JSTF', 'MATH', 'CBDT', 'CBLC', 'COLR', 'CPAL', 'SVG ', 'sbix', 'acnt',
  'avar', 'bdat', 'bloc', 'bsln', 'cvar', 'fdsc', 'feat', 'fmtx', 'fvar', 'gvar', 'hsty', 'just', 'lcar',
  'mort', 'morx', 'opbd', 'prop', 'trak', 'Zapf', 'Silf', 'Glat', 'Gloc', 'Feat', 'Sill',
];

/** UIntBase128: 7 bits a byte, most significant first, the high bit set on all but the last. */
function base128(n: number): number[] {
  const out = [n & 0x7f];
  for (n = Math.floor(n / 128); n > 0; n = Math.floor(n / 128)) out.unshift((n & 0x7f) | 0x80);
  return out;
}

/** A TrueType font as WOFF2 with no table transforms (the format allows that since 2018): the tables
 *  in tag order, compressed with brotli as one stream. */
function woff2(ttf: Buffer): Buffer {
  const count = ttf.readUInt16BE(4);
  const tables = Array.from({ length: count }, (_, i) => {
    const at = 12 + 16 * i;
    return { tag: ttf.toString('latin1', at, at + 4), offset: ttf.readUInt32BE(at + 8), length: ttf.readUInt32BE(at + 12) };
  }).sort((a, b) => (a.tag < b.tag ? -1 : 1));
  const dir: number[] = [];
  for (const { tag, length } of tables) {
    const known = KNOWN.indexOf(tag);
    // transform version 3 means "none" for glyf and loca, 0 for every other table
    dir.push((known < 0 ? 63 : known) | (tag === 'glyf' || tag === 'loca' ? 0xc0 : 0));
    if (known < 0) dir.push(...Buffer.from(tag, 'latin1'));
    dir.push(...base128(length));
  }
  const data = Buffer.concat(tables.map((t) => ttf.subarray(t.offset, t.offset + t.length)));
  const stream = brotliCompressSync(data, {
    params: {
      [constants.BROTLI_PARAM_MODE]: constants.BROTLI_MODE_FONT,
      [constants.BROTLI_PARAM_QUALITY]: 11,
      [constants.BROTLI_PARAM_SIZE_HINT]: data.length,
    },
  });
  const sfntSize = 12 + 16 * count + tables.reduce((n, t) => n + ((t.length + 3) & ~3), 0);
  const out = Buffer.alloc((48 + dir.length + stream.length + 3) & ~3);
  out.write('wOF2', 0, 'latin1');
  out.writeUInt32BE(ttf.readUInt32BE(0), 4);
  out.writeUInt32BE(out.length, 8);
  out.writeUInt16BE(count, 12);
  out.writeUInt32BE(sfntSize, 16);
  out.writeUInt32BE(stream.length, 20);
  out.writeUInt16BE(1, 24);
  Buffer.from(dir).copy(out, 48);
  stream.copy(out, 48 + dir.length);
  return out;
}

const ENTITIES: Record<string, string> = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: ' ', copy: '©' };

/** Every character the built pages show must be in CHARS or FALLBACK, or the browser draws it in a
 *  system font. Text that scripts insert is not checked. */
async function check() {
  const dist = new URL('../dist/', import.meta.url);
  const pages = (await readdir(dist, { recursive: true })).filter((f: string) => f.endsWith('.html'));
  const missing = new Set<string>();
  for (const page of pages) {
    const text = (await readFile(new URL(page, dist), 'utf8'))
      .replace(/<(head|script|style)\b[\s\S]*?<\/\1>/g, ' ')
      .replace(/<[^>]*>/g, ' ')
      .replace(/&(#x[\da-f]+|#\d+|\w+);/gi, (all: string, e: string) => {
        if (e[0] === '#') return String.fromCodePoint(e[1] === 'x' ? parseInt(e.slice(2), 16) : +e.slice(1));
        if (!(e in ENTITIES)) missing.add(all);
        return ENTITIES[e] ?? ' ';
      });
    for (const ch of text) if (!/\s/.test(ch) && !CHARS.includes(ch) && !FALLBACK.includes(ch)) missing.add(ch);
  }
  if (!missing.size) return;
  console.error(`The fonts lack ${[...missing].join(' ')}. Add them to CHARS in scripts/fonts.ts and run it again.`);
  process.exit(1);
}

if (process.argv[2] === 'check') await check();
else {
  const tmp = await mkdtemp(join(tmpdir(), 'weft-fonts-'));
  try {
    for (const font of FONTS) {
      const out = woff2(await subset(font, tmp));
      await writeFile(new URL(`../src/fonts/${font.out}`, import.meta.url), out);
      console.log(`src/fonts/${font.out}: ${out.length} bytes`);
    }
  } finally {
    await rm(tmp, { recursive: true, force: true });
  }
}
