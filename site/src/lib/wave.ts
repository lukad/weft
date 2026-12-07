// Draws rows of the simulation as SVG, following the rules of Weft's own painter
// (src/ui/paint.rs): a high bit fills its lane faintly under a 1.5px line, a bus is a run of
// hexagons with its value centred and cut short with an ellipsis, X is red, Z is orange, and an
// analog row is a stepped trace over a faint fill. Markers hang their flags in the ruler and the
// baseline is dashed below it. Everything happens at build time, so the page ships plain SVG that
// draws with scripts off.
//
// Every colour is a CSS variable (--wv-*), set by themeCss() from Weft's light and dark themes
// (src/theme.rs), so the pictures follow the page between light and dark.
import { signal, valueAt, type Signal, type Val } from '../data/sim';
import type { Names, Tint } from '../data/decode';

export type Radix = 'hex' | 'bin' | 'oct' | 'dec' | 'signed' | 'ascii' | 'pop' | 'enum';

export interface Row {
  path: string;
  label?: string;
  color: number; // index into the signal palette
  radix?: Radix;
  analog?: boolean | 'interp'; // a stepped trace, or 'interp' for Weft's interpolated one
  units?: number; // row height in row units
  indent?: number;
  group?: boolean; // a group header row: name only, no lane
  frac?: number; // fixed point: fraction bits under 'dec' or 'signed'
  invert?: boolean; // the bit transforms, applied in Weft's order: reverse, invert, Gray decode
  reverse?: boolean;
  gray?: boolean;
  names?: Names; // value names from a map file or a filter, shown in place of the number
  count?: number; // a decoder's group shows how many rows it has
}

export interface Marker {
  t: number;
  name: string;
}

export interface View {
  t0: number;
  t1: number;
  width: number; // px of the wave area
  seen?: number; // px of it that every screen shows: chips, and labels that start in it, stay inside it
  rowH: number;
  cursor?: number;
  baseline?: number;
  markers?: Marker[];
}

export const RULER_H = 28;
const CHAR_W = 7.22; // the mono face at 12px
const LANE_TOP = 3; // the ruler's label lane, as in paint.rs
const LANE_H = 16;
const CHIP_PAD = 5;
const CHIP_GAP = 3;
// Weft's signal hues without its purple, which stays the markers' own
const HUES = [142, 212, 186, 48, 26, 330, 0];

function hsl(h: number, s: number, l: number): string {
  s /= 100;
  l /= 100;
  const k = (n: number) => (n + h / 30) % 12;
  const a = s * Math.min(l, 1 - l);
  const f = (n: number) => l - a * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
  const hex = (x: number) => Math.round(x * 255).toString(16).padStart(2, '0');
  return `#${hex(f(0))}${hex(f(8))}${hex(f(4))}`;
}

/** Weft's wave colours for one theme, as CSS variable values. */
function colours(dark: boolean): Record<string, string> {
  const out: Record<string, string> = {
    bg: dark ? '#0b0b0c' : '#ffffff',
    ruler: dark ? '#161618' : '#f6f6f7',
    border: dark ? '#262629' : '#e4e4e7',
    grid: dark ? 'rgb(255 255 255 / .055)' : 'rgb(9 9 11 / .06)',
    text: dark ? '#ededef' : '#18181b',
    muted: dark ? '#8e8e96' : '#6b6b74',
    x: dark ? hsl(0, 85, 62) : hsl(0, 75, 48),
    z: dark ? hsl(38, 95, 58) : hsl(32, 95, 42),
    cursor: dark ? hsl(48, 100, 60) : hsl(220, 90, 50),
    'cursor-text': dark ? '#141414' : '#ffffff',
    baseline: dark ? hsl(195, 90, 65) : hsl(195, 90, 38),
    marker: dark ? hsl(280, 75, 72) : hsl(280, 60, 45),
    fill: dark ? '.14' : '.1',
    bitfill: dark ? '.13' : '.1',
    green: dark ? '#3fbf6f' : '#16833f',
    cyan: dark ? '#2ab5c7' : '#0e7f8f',
    link: dark ? '#5b93e6' : '#2563c9',
    red: dark ? hsl(0, 72, 62) : hsl(0, 78, 40),
  };
  HUES.forEach((h, i) => (out[`s${i}`] = dark ? hsl(h, 72, 62) : hsl(h, 78, 36)));
  out.s7 = dark ? '#c7c7c7' : '#595959';
  return out;
}

/** The --wv-* variables for both themes: light by default, dark when the system asks for it. */
export function themeCss(): string {
  const decl = (dark: boolean) =>
    Object.entries(colours(dark))
      .map(([k, v]) => `--wv-${k}:${v}`)
      .join(';');
  return `:root{${decl(false)}}@media (prefers-color-scheme: dark){:root{${decl(true)}}}`;
}

/** A row's signal colour. */
export const signalColour = (i: number) => `var(--wv-s${i % 8})`;

/** A map file's colour as theme.rs map_color reads it: a name from the signal palette, or red. */
const TINTS: Tint[] = ['green', 'blue', 'cyan', 'yellow', 'orange', 'pink'];
export const tintColour = (t: Tint) => (t === 'red' ? 'var(--wv-red)' : signalColour(TINTS.indexOf(t)));

/** A row's style variables for the name and value columns, each only where it differs from what
 *  weft-window.css assumes (one unit tall, no indent). */
export function rowVars(row: Row, colour = false, indent = true): string | undefined {
  const v: string[] = [];
  if ((row.units ?? 1) !== 1) v.push(`--u:${row.units}`);
  if (colour) v.push(`--c:${signalColour(row.color)}`);
  if (indent && row.indent) v.push(`--ind:${row.indent}`);
  return v.length ? v.join(';') : undefined;
}

const V = {
  ruler: 'var(--wv-ruler)',
  border: 'var(--wv-border)',
  grid: 'var(--wv-grid)',
  text: 'var(--wv-text)',
  muted: 'var(--wv-muted)',
  x: 'var(--wv-x)',
  z: 'var(--wv-z)',
  cursor: 'var(--wv-cursor)',
  cursorText: 'var(--wv-cursor-text)',
  baseline: 'var(--wv-baseline)',
  marker: 'var(--wv-marker)',
  fill: 'var(--wv-fill)',
  bitFill: 'var(--wv-bitfill)',
};

/** Paint as an inline style: presentation attributes cannot take CSS variables everywhere. */
function paint(p: Record<string, string | number | undefined>): string {
  const s = Object.entries(p)
    .filter(([, v]) => v !== undefined)
    .map(([k, v]) => `${k}:${v}`)
    .join(';');
  return `style="${s}"`;
}

const esc = (s: string) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
const r1 = (n: number) => Math.round(n * 10) / 10;

/** The same path in fewer bytes: each command in the shorter of its absolute and relative forms, a
 *  repeated command letter left out and no leading zeros. It reads M, L, H, V and Z, the commands the
 *  lanes are drawn with, and leaves any other path alone. Every point stays where it was. */
export function compactPath(d: string): string {
  if (/[^MLHVZ\d.\s-]/.test(d)) return d;
  const tokens = d.match(/[MLHVZ]|-?(?:\d+\.?\d*|\.\d+)/g) ?? [];
  const fmt = (n: number) => String(Math.round(n * 1000) / 1000).replace(/^(-?)0\./, '$1.');
  let out = '', prev = '', prevNum = '';
  let cx = 0, cy = 0, sx = 0, sy = 0;
  // the text of one command after what is already written, its letter left out when the reader
  // repeats the previous command (an L after an M repeats too)
  const write = (letter: string, vals: number[]) => {
    const repeat = prevNum && (letter === prev ? !/[Mm]/.test(letter) : (letter === 'L' && prev === 'M') || (letter === 'l' && prev === 'm'));
    let text = repeat ? '' : letter, last = repeat ? prevNum : '';
    for (const v of vals) {
      const n = fmt(v);
      const glued = !last || n.startsWith('-') || (n.startsWith('.') && last.includes('.'));
      text += (glued ? '' : ' ') + n;
      last = n;
    }
    return { text, last, as: repeat && /[Mm]/.test(prev) ? (letter === 'L' ? 'L' : 'l') : letter };
  };
  let cmd = '';
  for (let i = 0; i < tokens.length; ) {
    if (/[MLHVZ]/.test(tokens[i])) cmd = tokens[i++];
    else if (!cmd) return d;
    if (cmd === 'Z') {
      out += 'z';
      prev = 'z';
      prevNum = '';
      [cx, cy] = [sx, sy];
      cmd = '';
      continue;
    }
    const n = cmd === 'H' || cmd === 'V' ? 1 : 2;
    const a = tokens.slice(i, i + n).map(Number);
    i += n;
    const abs = a, rel = cmd === 'H' ? [a[0] - cx] : cmd === 'V' ? [a[0] - cy] : [a[0] - cx, a[1] - cy];
    if (cmd !== 'V') cx = a[0];
    if (cmd !== 'H') cy = cmd === 'V' ? a[0] : a[1];
    if (cmd === 'M') [sx, sy] = [cx, cy];
    const A = write(cmd, abs), R = write(cmd.toLowerCase(), rel);
    const pick = R.text.length < A.text.length ? R : A;
    out += pick.text;
    prev = pick.as;
    prevNum = pick.last;
    if (cmd === 'M') cmd = 'L';
  }
  return out;
}

export function rowName(row: Row): string {
  if (row.label) return row.label;
  const s = signal(row.path);
  const leaf = s.path.slice(s.path.lastIndexOf('.') + 1);
  return s.width > 1 && !s.bare ? `${leaf}[${s.width - 1}:0]` : leaf;
}

/** The names column wide enough for every row's name and its format tag, so nothing is cut. */
/** The format badge Weft shows beside a bus's name (format.rs Format::badge): the radix's short name,
 *  and none for a single bit or a real. An enum's names show under the default hex radix. */
export function badge(row: Row): string {
  if (row.group) return '';
  const s = signal(row.path);
  if (s.width <= 1) return row.invert ? '~' : '';
  // a row that takes its names from a map or a filter shows that map's or filter's name
  if (row.names) return row.names.by;
  const short: Record<Radix, string> = { hex: 'hex', bin: 'bin', oct: 'oct', dec: 'dec', signed: 'sdec', ascii: 'ascii', pop: 'pop', enum: 'hex' };
  const radix = row.radix ?? 'hex';
  const core = row.frac && (radix === 'dec' || radix === 'signed')
    ? `${radix === 'signed' ? 's' : 'u'}q${s.width - row.frac}.${row.frac}`
    : short[radix];
  return `${row.reverse ? 'rev ' : ''}${row.gray ? 'g2b ' : ''}${row.invert ? '~' : ''}${core}`;
}

/** A value after the row's bit transforms (format.rs Format::transform): reverse, invert, then
 *  Gray decode. Unknown values and reals pass through. */
export function transformed(row: Row, s: Signal, v: Val): Val {
  if (typeof v !== 'number' || s.width === 0 || !(row.invert || row.reverse || row.gray)) return v;
  const w = s.width;
  let n = v;
  if (row.reverse) {
    let r = 0;
    for (let i = 0; i < w; i++) if ((n >> i) & 1) r |= 1 << (w - 1 - i);
    n = r >>> 0;
  }
  if (row.invert) n = (~n & (2 ** w - 1)) >>> 0;
  if (row.gray) for (let sh = 1; sh < w; sh <<= 1) n ^= n >>> sh;
  return n >>> 0;
}

export function namesWidth(rows: Row[], opts: { tags?: boolean; min?: number } = {}): number {
  const { tags = true, min = 0 } = opts;
  const TEXT_W = 7.3; // the text face at 13px, a little over its mean advance
  const TAG_W = 6.6; // the tag at 12px
  let w = min;
  for (const row of rows) {
    const tag = badge(row);
    const lead = 8 + (row.indent ?? 0) * 14 + (row.group ? 10 : 3) + 7;
    const tagW = tags && tag ? 7 + tag.length * TAG_W : 0;
    w = Math.max(w, Math.ceil(lead + rowName(row).length * TEXT_W + tagW + 10));
  }
  return w;
}

/** A crop's names column (WaveCrop): its header with the view's count, and wide enough for that and for
 *  every name, with its format tag unless tags is off. */
export function cropNames(rows: Row[], opts: { count?: number; tags?: boolean; min?: number } = {}) {
  const head = `Signals (${opts.count ?? rows.filter((r) => !r.group).length})`;
  const min = Math.max(opts.min ?? 0, Math.ceil(16 + head.length * 7.6));
  return { head, width: namesWidth(rows, { tags: opts.tags ?? true, min }) };
}

export function formatValue(s: Signal, v: Val, radix: Radix = 'hex', frac = 0, names?: Names): string {
  if (v === null) return '';
  if (names && typeof v === 'number' && names.values[v]) return names.values[v].name;
  if (s.width === 0) return typeof v === 'number' ? v.toFixed(4).replace(/0+$/, '').replace(/\.$/, '') : String(v);
  const digits = radix === 'bin' ? s.width : radix === 'oct' ? Math.ceil(s.width / 3) : Math.ceil(s.width / 4);
  if (v === 'x' || v === 'z')
    return s.width === 1 ? v : v.repeat(radix === 'dec' || radix === 'signed' || radix === 'pop' ? 1 : digits);
  if (s.width === 1) return String(v);
  if (frac && (radix === 'dec' || radix === 'signed')) return fixed(v, s.width, frac, radix === 'signed');
  switch (radix) {
    case 'bin': return v.toString(2).padStart(s.width, '0');
    case 'oct': return v.toString(8).padStart(digits, '0');
    case 'pop': return String([...v.toString(2)].filter((c) => c === '1').length);
    case 'dec': return String(v);
    case 'signed': return String(v >= 2 ** (s.width - 1) ? v - 2 ** s.width : v);
    case 'ascii': return v >= 32 && v < 127 ? `'${String.fromCharCode(v)}'` : v === 10 ? "'\\n'" : `0x${v.toString(16)}`;
    case 'enum': return s.enumNames?.[v] ?? String(v);
    default: return v.toString(16).padStart(digits, '0');
  }
}

/** A fixed point value as format.rs `fixed` writes it: exact, up to 20 fraction digits. */
function fixed(v: number, width: number, frac: number, signed: boolean): string {
  const raw = BigInt(v);
  const negative = signed && ((raw >> BigInt(width - 1)) & 1n) === 1n;
  const mask = (1n << BigInt(width)) - 1n;
  const mag = negative ? (~raw + 1n) & mask : raw;
  const fm = (1n << BigInt(frac)) - 1n;
  let out = (negative ? '-' : '') + String(mag >> BigInt(frac));
  let f = mag & fm;
  if (f) {
    out += '.';
    for (let i = 0; i < 20 && f; i++) {
      f *= 10n;
      out += String(f >> BigInt(frac));
      f &= fm;
    }
    if (f) out += '\u2026';
  }
  return out;
}

/** Weft's label fit: the whole text, or cut with an ellipsis, or nothing. */
function fit(text: string, x0: number, x1: number): [string, number] | null {
  const avail = x1 - x0;
  const fits = Math.max(0, Math.floor(avail / CHAR_W));
  let t = text;
  if ([...text].length > fits) {
    if (fits < 3) return null;
    t = [...text].slice(0, fits - 1).join('') + '…';
  }
  const w = [...t].length * CHAR_W;
  return [t, x0 + (avail - w) / 2];
}

function niceStep(tPerPx: number, minPx = 96): number {
  const raw = tPerPx * minPx;
  const p = 10 ** Math.floor(Math.log10(raw));
  for (const m of [1, 2, 5, 10]) if (m * p >= raw) return m * p;
  return 10 * p;
}

export function timeLabel(t: number): string {
  if (t === 0) return '0 ns';
  if (Math.abs(t) >= 1000) return `${+(t / 1000).toFixed(3)} us`;
  return `${t} ns`;
}

/** A signed difference as Weft's format_delta writes it: +460 ns. */
export function deltaLabel(d: number): string {
  return `${d > 0 ? '+' : d < 0 ? '-' : ''}${timeLabel(Math.abs(d))}`;
}

/** A ruler label: every tick in the unit of the step between ticks, as Weft's format_tick does, so a
 *  100 ns step reads 900 ns, 1000 ns, 1100 ns and a 1 us step reads 1 us, 2 us. */
export function tickLabel(t: number, step: number): string {
  const us = step >= 1000;
  const inUnit = us ? step / 1000 : step;
  const v = us ? t / 1000 : t;
  const text = Number.isInteger(inUnit) ? String(Math.round(v)) : String(+v.toFixed(3));
  return `${text} ${us ? 'us' : 'ns'}`;
}

export function rowsHeight(rows: Row[], rowH: number) {
  return rows.reduce((h, r) => h + (r.units ?? 1) * rowH, 0);
}

interface Chip {
  x: number;
  w: number;
  hang: 'right' | 'left' | 'free';
}
const hits = (a: Chip, b: Chip) => a.x < b.x + b.w + CHIP_GAP && b.x < a.x + a.w + CHIP_GAP;
const chipW = (text: string) => [...text].length * CHAR_W + 2 * CHIP_PAD;

/** A chip's shape: square on the side of its line when it hangs off one, as paint.rs draws it. */
function chipPath(c: Chip): string {
  const { x, w } = c;
  const y = LANE_TOP, h = LANE_H;
  const r = c.hang === 'free' ? 4 : 3;
  const [tl, tr] = c.hang === 'right' ? [0, r] : c.hang === 'left' ? [r, 0] : [r, r];
  return (
    `M${r1(x + tl)} ${y}H${r1(x + w - tr)}` +
    (tr ? `a${tr} ${tr} 0 0 1 ${tr} ${tr}V${y + h - tr}a${tr} ${tr} 0 0 1 -${tr} ${tr}` : `V${y + h}`) +
    `H${r1(x + tl)}` +
    (tl ? `a${tl} ${tl} 0 0 1 -${tl} -${tl}V${y + tl}a${tl} ${tl} 0 0 1 ${tl} -${tl}Z` : `V${y}Z`)
  );
}

/** Where a marker's flag goes: right of its line, else left of it, else nowhere (paint.rs place_flag). */
function placeFlag(x: number, w: number, taken: Chip[], W: number): Chip | null {
  const options: Chip[] = [
    { x, w, hang: 'right' },
    { x: x - w, w, hang: 'left' },
  ];
  return options.find((o) => o.x >= 1 && o.x + o.w <= W - 1 && !taken.some((t) => hits(t, o))) ?? null;
}

/** One SVG: the ruler, the grid, every row's lane, the markers, the baseline and the cursor. */
export function waveSvg(rows: Row[], v: View, opts: { ruler?: boolean } = {}): string {
  const ruler = opts.ruler !== false;
  const top0 = ruler ? RULER_H : 0;
  const H = top0 + rowsHeight(rows, v.rowH);
  const W = v.width;
  // what a reader sees for sure, as Weft lays out its chips and labels in what its window shows
  const S = Math.min(W, v.seen ?? W);
  const x = (t: number) => ((t - v.t0) / (v.t1 - v.t0)) * W;
  const inView = (px: number) => px >= -1 && px <= W + 1;
  const out: string[] = [];
  const step = niceStep((v.t1 - v.t0) / W);
  const first = Math.ceil(v.t0 / step) * step;

  // grid
  let grid = '';
  for (let t = first; t <= v.t1; t += step) grid += `M${r1(x(t)) + 0.5} ${top0}V${H}`;
  out.push(`<path d="${grid}" ${paint({ fill: 'none', stroke: V.grid })}/>`);

  let y = top0;
  for (const row of rows) {
    const units = row.units ?? 1;
    const h = units * v.rowH;
    const col = signalColour(row.color);
    if (row.group) {
      out.push(`<rect x="0" y="${y}" width="${W}" height="${h}" ${paint({ fill: col, 'fill-opacity': '.06' })}/>`);
      y += h;
      continue;
    }
    const pad = Math.max(3, Math.round(v.rowH * 0.2));
    const top = y + pad, bottom = y + h - pad, mid = (top + bottom) / 2;
    const s = signal(row.path);
    const segs = s.changes
      .map(([t, val], i) => ({ t0: t, t1: s.changes[i + 1]?.[0] ?? Infinity, val: transformed(row, s, val) }))
      .filter((g) => g.t1 > v.t0 && g.t0 < v.t1);

    if (row.analog) {
      const nums = s.changes.map((ch) => ch[1]).filter((n): n is number => typeof n === 'number');
      const lo = Math.min(...nums), hi = Math.max(...nums);
      const yv = (n: number) => bottom - ((n - lo) / (hi - lo || 1)) * (bottom - top);
      let d = '', area = '';
      const pts: [number, number][] = [];
      if (row.analog === 'interp') {
        // a line through each value at the time it was taken
        for (const g of segs) if (typeof g.val === 'number') pts.push([r1(x(g.t0)), r1(yv(g.val))]);
        const last = segs[segs.length - 1];
        if (last && typeof last.val === 'number') pts.push([r1(Math.min(W + 2, x(last.t1))), r1(yv(last.val))]);
        if (pts.length) {
          d = 'M' + pts.map(([px, py]) => `${px} ${py}`).join('L');
          area = `M${pts[0][0]} ${bottom}L${pts.map(([px, py]) => `${px} ${py}`).join('L')}L${pts[pts.length - 1][0]} ${bottom}Z`;
        }
      }
      for (const g of row.analog === 'interp' ? [] : segs) {
        const a = Math.max(0, x(g.t0)), b = Math.min(W + 2, x(g.t1));
        if (typeof g.val !== 'number') {
          out.push(`<rect x="${r1(a)}" y="${top}" width="${r1(b - a)}" height="${bottom - top}" ${paint({ fill: V.x, 'fill-opacity': '.22' })}/>`);
          continue;
        }
        const yy = r1(yv(g.val));
        d += d ? `V${yy}H${r1(b)}` : `M${r1(a)} ${yy}H${r1(b)}`;
        area += `M${r1(a)} ${bottom}V${yy}H${r1(b)}V${bottom}Z`;
      }
      out.push(`<path d="${area}" ${paint({ fill: col, 'fill-opacity': V.fill })}/>`);
      out.push(`<path d="${d}" ${paint({ fill: 'none', stroke: col, 'stroke-width': 1.5, 'stroke-linejoin': 'round' })}/>`);
      if (units >= 2) {
        const fmt = (n: number) => formatValue(s, n, row.radix ?? 'dec', row.frac);
        out.push(`<text x="4" y="${y + 11}" class="wv-scale">${esc(fmt(hi))}</text>`);
        out.push(`<text x="4" y="${y + h - 3}" class="wv-scale">${esc(fmt(lo))}</text>`);
      }
      // where the cursor crosses the trace (paint.rs paint_analog_dots)
      if (v.cursor !== undefined && inView(x(v.cursor))) {
        let cy: number | null = null;
        if (row.analog === 'interp') {
          const i = pts.findIndex(([px]) => px > x(v.cursor!));
          if (i > 0) {
            const [ax, ay] = pts[i - 1], [bx, by] = pts[i];
            cy = ay + ((x(v.cursor) - ax) / (bx - ax || 1)) * (by - ay);
          }
        } else {
          const val = valueAt(s, v.cursor);
          if (typeof val === 'number') cy = yv(val);
        }
        if (cy !== null) out.push(`<circle cx="${r1(x(v.cursor))}" cy="${r1(cy)}" r="3" ${paint({ fill: col })}/>`);
      }
    } else if (s.width === 1) {
      // one line and one fill for each run of 0s and 1s: the line steps at every edge, and its square
      // corners cover what separate strokes with lengthened edges did. The fill is the area under
      // the line. An x or a z breaks the run and keeps its own edges.
      let prev: { level: string; ly: number } | null = null;
      let fill = '', line = '', edges = '', xs = '', zs = '';
      let run = '', high = false, fy = bottom;
      const endRun = () => {
        if (high) fill += run + (fy === top ? `V${bottom}` : '');
        run = '';
        high = false;
      };
      for (const g of segs) {
        const x0 = x(g.t0), x1 = x(g.t1);
        const a = r1(Math.max(0, x0)), b = r1(Math.min(W, x1));
        const level = g.val === 1 ? 'H' : g.val === 0 ? 'L' : g.val === 'z' ? 'Z' : 'X';
        const ly = level === 'H' ? top : level === 'L' ? bottom : mid;
        if (level === 'H' || level === 'L') {
          if (prev && (prev.level === 'H' || prev.level === 'L')) {
            if (prev.ly !== ly) line += `V${ly}`;
          } else {
            endRun();
            line += `M${a} ${ly}`;
            run = `M${a} ${bottom}`;
            fy = bottom;
          }
          line += `H${b}`;
          if (level === 'H') high = true;
          if (fy !== ly) run += `V${ly}`;
          fy = ly;
          run += `H${b}`;
        } else {
          endRun();
          if (level === 'Z') zs += `M${a} ${mid}H${b}`;
          else
            xs +=
              `<rect x="${a}" y="${top}" width="${r1(b - a)}" height="${bottom - top}" ${paint({ fill: V.x, 'fill-opacity': '.22' })}/>` +
              `<path d="M${a} ${top}H${b}M${a} ${bottom}H${b}" ${paint({ fill: 'none', stroke: V.x })}/>`;
        }
        if (prev && prev.level !== level && x0 >= 0) {
          const xe = r1(x0);
          if (level === 'X' || prev.level === 'X')
            edges += `<path d="M${xe} ${top}V${bottom}" ${paint({ fill: 'none', stroke: V.x, 'stroke-width': 1.5 })}/>`;
          else if (level === 'Z' || prev.level === 'Z')
            edges += `<path d="M${xe} ${prev.ly}V${ly}" ${paint({ fill: 'none', stroke: V.z, 'stroke-width': 1.5 })}/>`;
        }
        prev = { level, ly };
      }
      endRun();
      out.push(`<path d="${fill}" ${paint({ fill: col, 'fill-opacity': V.bitFill })}/>`);
      out.push(`<path d="${line}" ${paint({ fill: 'none', stroke: col, 'stroke-width': 1.5 })}/>`);
      if (zs) out.push(`<path d="${zs}" ${paint({ fill: 'none', stroke: V.z, 'stroke-width': 1.5 })}/>`);
      out.push(xs, edges);
    } else {
      // a bus: hexagons and labels, a value a map gives a colour in that colour
      let norm = '', xp = '', zp = '';
      const tinted = new Map<string, string>();
      const labels: string[] = [];
      for (const g of segs) {
        // the last value runs on past the right edge, with its point out of sight
        const x0 = x(g.t0), x1 = Math.min(x(g.t1), W + 4);
        if (x1 < -2 || x0 > W + 2 || g.val === null) continue;
        const sl = Math.min((x1 - x0) / 2, 3);
        const p = `M${r1(x0)} ${mid}L${r1(x0 + sl)} ${top}H${r1(x1 - sl)}L${r1(x1)} ${mid}L${r1(x1 - sl)} ${bottom}H${r1(x0 + sl)}Z`;
        const color = g.val === 'x' ? V.x : g.val === 'z' ? V.z : V.text;
        const tint = typeof g.val === 'number' ? row.names?.values[g.val]?.tint : undefined;
        if (g.val === 'x') xp += p;
        else if (g.val === 'z') zp += p;
        else if (tint) tinted.set(tint, (tinted.get(tint) ?? '') + p);
        else norm += p;
        const vx0 = Math.max(x0 + sl, 0) + 3, vx1 = Math.min(x1 - sl, x0 < S ? S : W) - 3;
        if (vx1 - vx0 < CHAR_W) continue;
        const f = fit(formatValue(s, g.val, row.radix, row.frac, row.names), vx0, vx1);
        // a value takes the text colour from weft-window.css, an x or a z its own
        const ink = color === V.text ? '' : ` ${paint({ fill: color })}`;
        if (f) labels.push(`<text x="${r1(f[1])}" y="${r1(mid + 4.2)}"${ink}>${esc(f[0])}</text>`);
      }
      out.push(`<path d="${norm}" ${paint({ fill: col, 'fill-opacity': V.fill, stroke: col, 'stroke-width': 1 })}/>`);
      for (const [tint, d] of tinted) {
        const c = tintColour(tint as Tint);
        out.push(`<path d="${d}" ${paint({ fill: c, 'fill-opacity': V.fill, stroke: c, 'stroke-width': 1 })}/>`);
      }
      if (xp) out.push(`<path d="${xp}" ${paint({ fill: V.x, 'fill-opacity': '.22', stroke: V.x, 'stroke-width': 1 })}/>`);
      if (zp) out.push(`<path d="${zp}" ${paint({ fill: V.z, 'fill-opacity': '.12', stroke: V.z, 'stroke-width': 1 })}/>`);
      out.push(`<g class="wv-val">${labels.join('')}</g>`);
    }
    y += h;
  }

  // the ruler's label lane: the cursor pill first, then each marker's flag where it has room, then
  // the baseline's delta in the free part of its span (paint.rs ruler_chips)
  const taken: Chip[] = [];
  let pill: { chip: Chip; text: string } | null = null;
  if (ruler && v.cursor !== undefined && inView(x(v.cursor)) && x(v.cursor) <= S + 1) {
    const text = timeLabel(v.cursor);
    const w = chipW(text);
    pill = { chip: { x: Math.max(1, Math.min(S - 1 - w, x(v.cursor) - w / 2)), w, hang: 'free' }, text };
    taken.push(pill.chip);
  }
  const flags = (v.markers ?? [])
    .map((m) => ({ line: x(m.t), m }))
    .filter((f) => inView(f.line))
    .sort((a, b) => a.line - b.line)
    .map(({ line, m }) => {
      const chip = ruler ? placeFlag(line, chipW(m.name), taken, S) : null;
      if (chip) taken.push(chip);
      return { line, chip, text: m.name };
    });
  let delta: { chip: Chip; text: string } | null = null;
  if (ruler && v.baseline !== undefined && v.cursor !== undefined) {
    const xa = x(v.baseline), xb = x(v.cursor);
    let a = Math.max(0, Math.min(xa, xb)), b = Math.min(S, Math.max(xa, xb));
    if (pill) {
      if (xb > xa) b = Math.min(b, pill.chip.x);
      else a = Math.max(a, pill.chip.x + pill.chip.w);
    }
    const text = deltaLabel(v.cursor - v.baseline);
    const w = chipW(text);
    const chip: Chip = { x: (a + b - w) / 2, w, hang: 'free' };
    if (b - a >= w + 2 * CHIP_GAP + 8 && !taken.some((t) => hits(t, chip))) {
      delta = { chip, text };
      taken.push(chip);
    }
  }

  // the ruler, its ticks and the labels the chips leave clear
  if (ruler) {
    out.push(`<rect x="0" y="0" width="${W}" height="${RULER_H}" ${paint({ fill: V.ruler })}/>`);
    out.push(`<path d="M0 ${RULER_H - 0.5}H${W}" ${paint({ fill: 'none', stroke: V.border })}/>`);
    const minor = step / 5;
    let ticks = '';
    for (let t = Math.ceil(v.t0 / minor) * minor; t <= v.t1; t += minor) {
      const major = Math.abs(t / step - Math.round(t / step)) < 1e-6;
      const xx = r1(x(t)) + 0.5;
      ticks += `M${xx} ${RULER_H - (major ? 9 : 4)}V${RULER_H}`;
      const label = tickLabel(Math.round(t), step);
      const lx = x(t) + 4;
      const extent: Chip = { x: lx, w: [...label].length * CHAR_W, hang: 'free' };
      if (major && !taken.some((c) => hits(c, extent))) out.push(`<text x="${r1(lx)}" y="16" class="wv-tick">${label}</text>`);
    }
    out.push(`<path d="${ticks}" ${paint({ fill: 'none', stroke: V.muted, 'stroke-opacity': '.6' })}/>`);
  }

  // the baseline's span in the ruler and its delta
  if (ruler && v.baseline !== undefined && v.cursor !== undefined) {
    const a = Math.max(0, x(Math.min(v.baseline, v.cursor))), b = Math.min(W, x(Math.max(v.baseline, v.cursor)));
    if (b > a) out.push(`<rect x="${r1(a)}" y="0" width="${r1(b - a)}" height="${RULER_H}" ${paint({ fill: V.baseline, 'fill-opacity': '.14' })}/>`);
  }
  if (delta) {
    const d = chipPath(delta.chip);
    out.push(`<path d="${d}" ${paint({ fill: V.ruler })}/><path d="${d}" ${paint({ fill: V.baseline, 'fill-opacity': '.22' })}/>`);
    out.push(`<text x="${r1(delta.chip.x + CHIP_PAD)}" y="15.5" class="wv-chip" ${paint({ fill: V.baseline })}>${esc(delta.text)}</text>`);
  }

  // the baseline: dashed over the rows, solid in the ruler
  if (v.baseline !== undefined && inView(x(v.baseline))) {
    const bx = r1(x(v.baseline)) + 0.5;
    out.push(`<path d="M${bx} ${top0}V${H}" ${paint({ fill: 'none', stroke: V.baseline, 'stroke-dasharray': '4 3' })}/>`);
    if (ruler) out.push(`<path d="M${bx} 0V${RULER_H}" ${paint({ fill: 'none', stroke: V.baseline })}/>`);
  }

  // markers: the line, solid in the ruler and a little faint over the rows, and its flag
  for (const f of flags) {
    const lx = r1(f.line) + 0.5;
    out.push(`<path d="M${lx} ${top0}V${H}" ${paint({ fill: 'none', stroke: V.marker, 'stroke-opacity': '.75' })}/>`);
    if (ruler) out.push(`<path d="M${lx} ${LANE_TOP}V${RULER_H}" ${paint({ fill: 'none', stroke: V.marker })}/>`);
    if (f.chip) {
      out.push(`<path d="${chipPath(f.chip)}" ${paint({ fill: V.marker })}/>`);
      out.push(`<text x="${r1(f.chip.x + CHIP_PAD)}" y="15.5" class="wv-chip" ${paint({ fill: V.cursorText })}>${esc(f.text)}</text>`);
    }
  }

  // the cursor over everything, its pill last
  if (v.cursor !== undefined && inView(x(v.cursor))) {
    const cx = r1(x(v.cursor)) + 0.5;
    out.push(`<path d="M${cx} 0V${H}" ${paint({ fill: 'none', stroke: V.cursor })}/>`);
  }
  if (pill) {
    out.push(`<path d="${chipPath(pill.chip)}" ${paint({ fill: V.cursor })}/>`);
    out.push(`<text x="${r1(pill.chip.x + CHIP_PAD)}" y="15.5" class="wv-chip" ${paint({ fill: V.cursorText })}>${esc(pill.text)}</text>`);
  }

  const body = out.join('').replace(/ d="([^"]*)"/g, (_, d: string) => ` d="${compactPath(d)}"`);
  return `<svg class="wv" xmlns="http://www.w3.org/2000/svg" width="${W}" height="${H}" aria-hidden="true" focusable="false">${body}</svg>`;
}

/** Values at the cursor, for the value column. */
export function valuesAt(rows: Row[], t: number) {
  return rows.map((row) => {
    if (row.group) return { text: '', unknown: false, z: false };
    const s = signal(row.path);
    const val = transformed(row, s, valueAt(s, t));
    return { text: formatValue(s, val, row.radix, row.frac, row.names), unknown: val === 'x' || val === 'z', z: val === 'z' };
  });
}
