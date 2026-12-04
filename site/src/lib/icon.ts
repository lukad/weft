// The bitmap favicons, rendered at build time from the app icon (public/favicon.svg, a symlink to
// assets/icon/weft.svg). Browsers take the SVG, but Google's favicon crawler and older clients want a
// bitmap: /favicon.ico (16, 32 and 48 px), a 192 px PNG and the 180 px Apple touch icon.
import sharp from 'sharp';
import svg from '../../public/favicon.svg?raw';

// The icon's 1024 canvas has a 100 px margin around the rounded body, like every macOS icon.
const CANVAS = 1024;
const MARGIN = 100;

// A square PNG of the whole icon, margin included.
export function png(size: number): Promise<Buffer> {
  // librsvg renders at 72 dpi by default: scale the density so the SVG is drawn at the target size
  // or larger, never upscaled from a smaller bitmap.
  const density = Math.max(72, (72 * size * 2) / CANVAS);
  return sharp(Buffer.from(svg), { density }).resize(size, size).png().toBuffer();
}

// The body alone, edge to edge. iOS rounds the corners of a touch icon itself and fills transparency
// with black, so the margin has to go.
export async function touchPng(size: number): Promise<Buffer> {
  const full = await sharp(Buffer.from(svg)).png().toBuffer();
  const body = CANVAS - 2 * MARGIN;
  return sharp(full)
    .extract({ left: MARGIN, top: MARGIN, width: body, height: body })
    .resize(size, size)
    .png()
    .toBuffer();
}

// An ICO file holding one PNG per size. Browsers and Windows Vista and later read PNG entries.
export async function ico(sizes: number[]): Promise<Uint8Array> {
  const images = await Promise.all(sizes.map(png));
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
