// What Weft's built-in decoders and a value filter make of the simulated run, worked out at build time
// by the rules of weft-core's derive/uart.rs and derive/spi.rs: rows of their own with nothing drawn
// between transactions. The value names a map file or a filter program gives a bus are here too.
import { signal, valueAt, addDerived, type Change, type Signal, type Val } from './sim';

const D = 'TOP.tb_soc.dut';

/** A decoder's output as Weft builds it: a value from each push, a gap where none holds. */
class Out {
  changes: Change[] = [[0, null]];
  push(t: number, v: Val) {
    const last = this.changes[this.changes.length - 1];
    if (last[0] === t) last[1] = v;
    else if (last[1] !== v || v !== null) this.changes.push([t, v]);
  }
}

/** A signal's level just before t, as the flip-flop that takes it in sees it. */
const before = (s: Signal, t: number) => valueAt(s, t - 1);

/** Bits most significant first as one value, or x when any bit is x, z when all are z. */
function bitsValue(bits: Val[]): Val {
  if (bits.every((b) => b === 'z')) return 'z';
  if (bits.some((b) => typeof b !== 'number')) return 'x';
  return bits.reduce<number>((n, b) => n * 2 + (b as number), 0);
}

/** UART, 8N1: a frame starts where the line falls from idle, bits are read in the middle of each bit
 *  time, and the byte shows from the start bit to the end of the stop bit. */
export function uart(name: string, line: string, baud: number): string {
  const s = signal(line);
  const bit = 1e9 / baud; // the run's timescale is 1 ns
  const data = new Out();
  let ready = 0;
  for (let k = 1; k < s.changes.length; k++) {
    const [t, v] = s.changes[k];
    if (v !== 0 || s.changes[k - 1][1] !== 1 || t < ready) continue;
    const at = (i: number) => valueAt(s, t + i * bit);
    if (at(0.5) !== 0) continue; // a glitch, not a start bit
    const bits = Array.from({ length: 8 }, (_, i) => at(1.5 + i)).reverse();
    data.push(t, bitsValue(bits));
    data.push(t + 10 * bit, null);
    ready = t + 9.5 * bit;
  }
  return addDerived({ path: `decoder.${name}.data`, width: 8, changes: data.changes, bare: true }).path;
}

/** SPI mode 0, 8-bit words: each lane read just before the rising clock edge while chip select is low,
 *  a word shown from its first edge to the next word, or until chip select lets go. */
export function spi(name: string, scope: string): { mosi: string; miso: string } {
  const sclk = signal(`${scope}.sclk`), cs = signal(`${scope}.cs_n`);
  const lanes = ['mosi', 'miso'].map((lane) => ({ lane, s: signal(`${scope}.${lane}`), out: new Out(), bits: [] as Val[] }));
  let start: number | null = null;
  let last = 0;
  for (let k = 1; k < sclk.changes.length; k++) {
    const [t, v] = sclk.changes[k];
    if (v !== 1 || sclk.changes[k - 1][1] !== 0 || before(cs, t) !== 0) continue;
    start ??= t;
    last = t;
    for (const l of lanes) l.bits.push(before(l.s, t));
    if (lanes[0].bits.length === 8) {
      for (const l of lanes) l.out.push(start, bitsValue(l.bits)), (l.bits = []);
      start = null;
    }
  }
  const released = cs.changes.find(([t, v]) => t > last && v === 1)?.[0] ?? last;
  const paths = lanes.map(({ lane, out }) => {
    out.push(released, null);
    return addDerived({ path: `decoder.${name}.${lane}`, width: 8, changes: out.changes, bare: true }).path;
  });
  return { mosi: paths[0], miso: paths[1] };
}

/** A decoder's error row. The run has no errors, so it stays empty, as in Weft. */
const errors = (name: string) => addDerived({ path: `decoder.${name}.error`, width: 0, changes: [[0, null]], bare: true }).path;

/** The console the firmware prints on, and the flash's JEDEC id read, as the project file sets them up. */
export const CONSOLE = uart('console', `${D}.uart0.tx`, 12_500_000);
export const FLASH = spi('flash', `${D}.spi0`);
export const CONSOLE_ERR = errors('console');
export const FLASH_ERR = errors('flash');

// The value names a row can take: a name for each value, with an optional colour, the palette's
// names as a map file writes them (`?blue?`).
export type Tint = 'green' | 'blue' | 'cyan' | 'yellow' | 'orange' | 'pink' | 'red';
export interface Names {
  by: string; // the map's or the filter's name, which the row shows as its badge
  values: Record<number, { name: string; tint?: Tint }>;
}

/** The UART's registers as the map file on the page names them. Other addresses stay numbers. */
export const REGS: Names = {
  by: 'regs',
  values: {
    0x4000_0000: { name: 'UART_TXDATA', tint: 'green' },
    0x4000_0004: { name: 'UART_STATUS', tint: 'blue' },
  },
};

/** The map file itself, as the page shows it: GTKWave reads it too, the comment lines are Weft's. */
export const REGS_MAP = [
  '# signals: TOP.**.awaddr, TOP.**.araddr',
  '# radix: hex',
  '4000_0000  ?green?UART_TXDATA',
  '4000_0004  ?blue?UART_STATUS',
];

const ABI = ['zero', 'ra', 'sp', 'gp', 'tp', 't0', 't1', 't2', 's0', 's1', 'a0', 'a1', 'a2', 'a3', 'a4', 'a5'];
const reg = (n: number) => ABI[n] ?? `x${n}`;
const hex = (n: number) => (n < 0 ? `-0x${(-n).toString(16)}` : `0x${n.toString(16)}`);
const sext = (v: number, bits: number) => (v & (1 << (bits - 1)) ? v - (1 << bits) : v);

/** What a disassembler filter answers for an RV32I word: the instructions the bench's program uses,
 *  branch targets as offsets, since a filter sees the word and not its address. */
export function disasm(w: number): string {
  const op = w & 0x7f, rd = (w >>> 7) & 31, f3 = (w >>> 12) & 7, rs1 = (w >>> 15) & 31, rs2 = (w >>> 20) & 31;
  const immI = sext(w >>> 20, 12);
  switch (op) {
    case 0x37: return `lui ${reg(rd)}, ${hex(w >>> 12)}`;
    case 0x13:
      if (w === 0x13) return 'nop';
      return `${f3 === 7 ? 'andi' : 'addi'} ${reg(rd)}, ${reg(rs1)}, ${immI}`;
    case 0x03: return `${f3 === 4 ? 'lbu' : 'lw'} ${reg(rd)}, ${immI}(${reg(rs1)})`;
    case 0x23: return `sw ${reg(rs2)}, ${sext(((w >>> 25) << 5) | rd, 12)}(${reg(rs1)})`;
    case 0x63: {
      const off = sext((((w >>> 31) & 1) << 12) | (((w >>> 7) & 1) << 11) | (((w >>> 25) & 0x3f) << 5) | (((w >>> 8) & 0xf) << 1), 13);
      return `${f3 === 1 ? 'bne' : 'beq'} ${reg(rs1)}, ${reg(rs2)}, ${hex(off)}`;
    }
    case 0x6f: {
      const off = sext((((w >>> 31) & 1) << 20) | (((w >>> 12) & 0xff) << 12) | (((w >>> 20) & 1) << 11) | (((w >>> 21) & 0x3ff) << 1), 21);
      return rd === 0 ? `j ${hex(off)}` : `jal ${reg(rd)}, ${hex(off)}`;
    }
    default: return '';
  }
}

/** The names the disassembler filter gave each instruction word in the run. */
export const DISASM: Names = {
  by: 'rv-disasm',
  values: Object.fromEntries(
    signal(`${D}.cpu.instr`)
      .changes.map(([, v]) => v)
      .filter((v): v is number => typeof v === 'number')
      .map((v) => [v, { name: disasm(v) }]),
  ),
};
