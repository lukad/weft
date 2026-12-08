// The favicons, made at build time from the app icon (src/assets/app-icon.svg, a symlink to
// assets/icon/weft.svg). Browsers take the SVG, but Google's favicon crawler and older clients want a
// bitmap: /favicon.ico (16, 32 and 48 px), a 192 px PNG and the 180 px Apple touch icon.
import sharp from 'sharp';
import appIcon from '../assets/app-icon.svg?raw';

export { appIcon };

// The app icon's 1024 canvas has a 100 px margin around the rounded body, like every macOS icon. Both
// favicon shapes drop the margin and the drop shadow that falls into it, so the body fills the canvas.
const MARGIN = 100;
const BODY = 1024 - 2 * MARGIN;
const SHADOW = '<use href="#body" y="12" fill="#000" opacity="0.4" filter="url(#drop)"/>';
const FRAME = 'width="1024" height="1024" viewBox="0 0 1024 1024"';
const BODY_PATH = /<path id="body" d="[^"]*"\/>/;

function edgeToEdge(svg: string): string {
  if (!svg.includes(SHADOW) || !svg.includes(FRAME) || !BODY_PATH.test(svg)) {
    throw new Error('assets/icon/weft.svg changed: update the favicon crop in site/src/lib/icon.ts');
  }
  return svg.replace(SHADOW, '').replace(FRAME, `width="${BODY}" height="${BODY}" viewBox="${MARGIN} ${MARGIN} ${BODY} ${BODY}"`);
}

// The rounded body, edge to edge. iOS rounds the corners of a touch icon itself and fills transparency
// with black, so the margin has to go.
export const tile = edgeToEdge(appIcon);

// The favicon: the body as a disc that fills the canvas. Google shows a favicon on a white disc, where
// any square leaves white corners or a cut-off tile, and a round mark sits there as a clean badge. The
// warp and weft shrink to 90% so the top and bottom rows clear the rim, and the warp threads grow so
// they still reach it.
const WEAVE_SCALE = 0.9;
const WARP_THREAD = /M(\d+) 80V944/g;

function disc(svg: string): string {
  if (!svg.includes('<!-- Warp:') || !svg.includes('<!-- Rim:') || !WARP_THREAD.test(svg)) {
    throw new Error('assets/icon/weft.svg changed: update the round favicon in site/src/lib/icon.ts');
  }
  const inset = `translate(512 512) scale(${WEAVE_SCALE}) translate(-512 -512)`;
  return svg
    .replace(BODY_PATH, `<circle id="body" cx="512" cy="512" r="${BODY / 2}"/>`)
    .replace('<!-- Warp:', `<g transform="${inset}">\n    <!-- Warp:`)
    .replace('<!-- Rim:', '</g>\n    <!-- Rim:')
    .replace(WARP_THREAD, 'M$1 -100V1124');
}

export const favicon = disc(tile);

// A square PNG of an icon drawn on the body's canvas.
export function png(svg: string, size: number): Promise<Buffer> {
  // librsvg renders at 72 dpi by default: scale the density so the SVG is drawn at the target size
  // or larger, never upscaled from a smaller bitmap.
  const density = Math.max(72, (72 * size * 2) / BODY);
  return sharp(Buffer.from(svg), { density }).resize(size, size).png().toBuffer();
}

// An ICO file holding one PNG per size. Browsers and Windows Vista and later read PNG entries.
export async function ico(sizes: number[]): Promise<Uint8Array> {
  const images = await Promise.all(sizes.map((size) => png(favicon, size)));
  const header = 6 + 16 * images.length;
  const out = Buffer.alloc(header + images.reduce((n, b) => n + b.length, 0));
  out.writeUInt16LE(0, 0); // reserved
  out.writeUInt16LE(1, 2); // type: icon
  out.writeUInt16LE(images.length, 4);
  let offset = header;
  images.forEach((data, i) => {
    const entry = 6 + 16 * i;
    const size = sizes[i] >= 256 ? 0 : sizes[i]; // 0 means 256
    out.writeUInt8(size, entry);
    out.writeUInt8(size, entry + 1);
    out.writeUInt8(0, entry + 2); // no palette
    out.writeUInt8(0, entry + 3); // reserved
    out.writeUInt16LE(1, entry + 4); // colour planes
    out.writeUInt16LE(32, entry + 6); // bits per pixel
    out.writeUInt32LE(data.length, entry + 8);
    out.writeUInt32LE(offset, entry + 12);
    data.copy(out, offset);
    offset += data.length;
  });
  return new Uint8Array(out);
}
