// A small cycle model of an SoC test bench: an RV32I core runs a real program that copies a
// string from RAM to a UART over AXI4-Lite, beside an ADC sampling a tone and an SPI flash read.
// The page draws its waveforms from this, and scripts/write-vcd.ts writes the same run as a VCD
// file that opens in Weft, so the pictures on the site match what the app shows.

export type Val = number | 'x' | 'z' | null; // null: a gap between a decoder's transactions, drawn as nothing
export type Change = [t: number, v: Val];

export interface Signal {
  path: string; // full hierarchical path, dots between scopes
  width: number; // 1 for a bit, 0 for a real
  changes: Change[]; // sorted by time, first change at t = 0
  enumNames?: Record<number, string>;
  bare?: boolean; // a decoder's row, named without a bit range as Weft names it
}

export const CLK_PERIOD = 20; // 50 MHz
export const END_TIME = 6000; // ns

const CLKS_PER_BIT = 4; // 12.5 MBd, a test bench speed
const FIFO_DEPTH = 3;
const UART_BASE = 0x4000_0000;
const RAM_BASE = 0x2000_0000;
export const MESSAGE = 'weft 0.1.0\n';

// RV32I encoders, enough for the program below.
const X = { zero: 0, a0: 10, a1: 11, a2: 12, a3: 13 } as const;
const u = (n: number) => n >>> 0;
const lui = (rd: number, imm: number) => u((imm << 12) | (rd << 7) | 0x37);
const itype = (op: number, f3: number, rd: number, rs1: number, imm: number) =>
  u(((imm & 0xfff) << 20) | (rs1 << 15) | (f3 << 12) | (rd << 7) | op);
const addi = (rd: number, rs1: number, imm: number) => itype(0x13, 0, rd, rs1, imm);
const andi = (rd: number, rs1: number, imm: number) => itype(0x13, 7, rd, rs1, imm);
const lw = (rd: number, rs1: number, imm: number) => itype(0x03, 2, rd, rs1, imm);
const lbu = (rd: number, rs1: number, imm: number) => itype(0x03, 4, rd, rs1, imm);
const sw = (rs2: number, rs1: number, imm: number) =>
  u((((imm >> 5) & 0x7f) << 25) | (rs2 << 20) | (rs1 << 15) | (2 << 12) | ((imm & 0x1f) << 7) | 0x23);
const btype = (f3: number, rs1: number, rs2: number, off: number) =>
  u(
    (((off >> 12) & 1) << 31) |
      (((off >> 5) & 0x3f) << 25) |
      (rs2 << 20) |
      (rs1 << 15) |
      (f3 << 12) |
      (((off >> 1) & 0xf) << 8) |
      (((off >> 11) & 1) << 7) |
      0x63,
  );
const beq = (rs1: number, rs2: number, off: number) => btype(0, rs1, rs2, off);
const bne = (rs1: number, rs2: number, off: number) => btype(1, rs1, rs2, off);
const jal = (rd: number, off: number) =>
  u(
    (((off >> 20) & 1) << 31) |
      (((off >> 1) & 0x3ff) << 21) |
      (((off >> 11) & 1) << 20) |
      (((off >> 12) & 0xff) << 12) |
      (rd << 7) |
      0x6f,
  );

type Op =
  | { k: 'lui'; rd: number; imm: number }
  | { k: 'addi'; rd: number; rs1: number; imm: number }
  | { k: 'andi'; rd: number; rs1: number; imm: number }
  | { k: 'lw' | 'lbu'; rd: number; rs1: number; imm: number }
  | { k: 'sw'; rs2: number; rs1: number; imm: number }
  | { k: 'beq' | 'bne'; rs1: number; rs2: number; off: number }
  | { k: 'jal'; rd: number; off: number };

// `_start`: a0 holds the UART, a1 the message. It copies bytes until the NUL and waits while the
// TX FIFO is full.
const PROGRAM: Op[] = [
  { k: 'lui', rd: X.a0, imm: UART_BASE >>> 12 }, // 0x00
  { k: 'lui', rd: X.a1, imm: RAM_BASE >>> 12 }, // 0x04
  { k: 'lbu', rd: X.a2, rs1: X.a1, imm: 0 }, // 0x08 loop
  { k: 'beq', rs1: X.a2, rs2: X.zero, off: 0x2c - 0x0c }, // 0x0c
  { k: 'lw', rd: X.a3, rs1: X.a0, imm: 4 }, // 0x10 wait: STATUS
  { k: 'andi', rd: X.a3, rs1: X.a3, imm: 1 }, // 0x14 TX full
  { k: 'bne', rs1: X.a3, rs2: X.zero, off: 0x10 - 0x18 }, // 0x18
  { k: 'sw', rs2: X.a2, rs1: X.a0, imm: 0 }, // 0x1c TXDATA
  { k: 'addi', rd: X.a1, rs1: X.a1, imm: 1 }, // 0x20
  { k: 'jal', rd: X.zero, off: 0x08 - 0x24 }, // 0x24
  { k: 'addi', rd: X.zero, rs1: X.zero, imm: 0 }, // 0x28
  { k: 'jal', rd: X.zero, off: 0 }, // 0x2c done
];

function encode(op: Op): number {
  switch (op.k) {
    case 'lui': return lui(op.rd, op.imm);
    case 'addi': return addi(op.rd, op.rs1, op.imm);
    case 'andi': return andi(op.rd, op.rs1, op.imm);
    case 'lw': return lw(op.rd, op.rs1, op.imm);
    case 'lbu': return lbu(op.rd, op.rs1, op.imm);
    case 'sw': return sw(op.rs2, op.rs1, op.imm);
    case 'beq': return beq(op.rs1, op.rs2, op.off);
    case 'bne': return bne(op.rs1, op.rs2, op.off);
    case 'jal': return jal(op.rd, op.off);
  }
}

class Recorder {
  signals = new Map<string, Signal>();
  add(path: string, width: number, init: Val, enumNames?: Record<number, string>) {
    this.signals.set(path, { path, width, changes: [[0, init]], enumNames });
  }
  set(path: string, t: number, v: Val) {
    const s = this.signals.get(path)!;
    const last = s.changes[s.changes.length - 1];
    if (last[1] === v) return;
    if (last[0] === t) {
      last[1] = v;
      // drop a change that only undid the one before it
      const prev = s.changes[s.changes.length - 2];
      if (prev && prev[1] === v) s.changes.pop();
      return;
    }
    s.changes.push([t, v]);
  }
}

export const CPU_STATES: Record<number, string> = { 0: 'FETCH', 1: 'EXEC', 2: 'MEM', 3: 'WB' };
export const UART_STATES: Record<number, string> = { 0: 'IDLE', 1: 'START', 2: 'DATA', 3: 'STOP' };

// Verilator's dumps put the testbench under TOP
const P = 'TOP.tb_soc';
const D = `${P}.dut`;

function simulate(): Map<string, Signal> {
  const r = new Recorder();
  r.add(`${P}.clk`, 1, 0);
  r.add(`${P}.rst_n`, 1, 0);
  r.add(`${D}.cpu.pc`, 32, 'x');
  r.add(`${D}.cpu.instr`, 32, 'x');
  r.add(`${D}.cpu.state`, 2, 'x', CPU_STATES);
  r.add(`${D}.cpu.a1`, 32, 'x');
  r.add(`${D}.cpu.a2`, 32, 'x');
  for (const n of ['awvalid', 'awready', 'wvalid', 'wready', 'bvalid', 'arvalid', 'arready', 'rvalid']) {
    r.add(`${D}.axi.${n}`, 1, 0);
  }
  r.add(`${D}.axi.bready`, 1, 1);
  r.add(`${D}.axi.rready`, 1, 1);
  r.add(`${D}.axi.awaddr`, 32, 'x');
  r.add(`${D}.axi.wdata`, 32, 'x');
  r.add(`${D}.axi.wstrb`, 4, 'x');
  r.add(`${D}.axi.araddr`, 32, 'x');
  r.add(`${D}.axi.rdata`, 32, 'x');
  r.add(`${D}.uart0.tx`, 1, 1);
  r.add(`${D}.uart0.tx_level`, 2, 0);
  r.add(`${D}.uart0.tx_busy`, 1, 0);
  r.add(`${D}.uart0.state`, 2, 0, UART_STATES);
  r.add(`${D}.uart0.shift`, 8, 'x');
  // the TX FIFO's pointers, Gray-coded as an async FIFO crosses them between clocks
  r.add(`${D}.uart0.wptr`, 3, 0);
  r.add(`${D}.uart0.rptr`, 3, 0);
  r.add(`${D}.adc0.dout`, 12, 'x');
  r.add(`${D}.adc0.valid`, 1, 0);
  r.add(`${D}.spi0.cs_n`, 1, 1);
  r.add(`${D}.spi0.sclk`, 1, 0);
  r.add(`${D}.spi0.mosi`, 1, 0);
  r.add(`${D}.spi0.miso`, 1, 'z');
  r.add(`${P}.vdd_sense`, 0, 3.3);

  const cycles = Math.floor(END_TIME / CLK_PERIOD);
  const RESET_RELEASE = 45; // rst_n rises between edges, as a bench drives it

  // the bench's RAM holds the message, NUL-terminated
  const ram = [...MESSAGE].map((c) => c.charCodeAt(0)).concat(0);

  let pc = 0;
  let state = 0; // FETCH
  let instr = 0;
  const regs = new Array(32).fill(0);
  let busPhase: 'idle' | 'addr' | 'resp' = 'idle';
  const fifo: number[] = [];
  let wptr = 0, rptr = 0;
  const gray = (n: number) => (n ^ (n >> 1)) & 7;
  let uState = 0, uBit = 0, uCount = 0, shift = 0;
  // the ADC samples a 625 kHz tone every 2 clocks (25 MS/s) at 12 bits
  let adcPhase = 0;
  // a DMA reads the SPI flash's JEDEC id from cycle 40 on: 0x9f out on mosi, three bytes back on miso
  const SPI_START = 40, SPI_CMD = 0x9f, SPI_BYTES = [0xef, 0x40, 0x18];

  r.set(`${P}.rst_n`, RESET_RELEASE, 1);

  for (let n = 0; n < cycles; n++) {
    const t = 10 + n * CLK_PERIOD; // rising edge
    r.set(`${P}.clk`, t, 1);
    r.set(`${P}.clk`, t + CLK_PERIOD / 2, 0);
    const rst = t < RESET_RELEASE;

    // cpu and AXI master
    if (rst) {
      r.set(`${D}.cpu.pc`, t, 0);
      r.set(`${D}.cpu.state`, t, 0);
    } else {
      if (state === 0) {
        // FETCH from the tightly coupled ROM
        const idx = pc / 4;
        instr = idx < PROGRAM.length ? encode(PROGRAM[idx]) : 0x13;
        r.set(`${D}.cpu.instr`, t, instr);
        state = 1;
      } else if (state === 1) {
        // EXEC
        const op = PROGRAM[pc / 4];
        let next = pc + 4;
        switch (op.k) {
          case 'lui': regs[op.rd] = u(op.imm << 12); break;
          case 'addi': if (op.rd) regs[op.rd] = u(regs[op.rs1] + op.imm); break;
          case 'andi': regs[op.rd] = regs[op.rs1] & op.imm; break;
          case 'beq': if (regs[op.rs1] === regs[op.rs2]) next = pc + op.off; break;
          case 'bne': if (regs[op.rs1] !== regs[op.rs2]) next = pc + op.off; break;
          case 'jal': next = pc + op.off; break;
          case 'lw':
          case 'lbu': {
            const addr = u(regs[op.rs1] + op.imm);
            r.set(`${D}.axi.araddr`, t, addr);
            r.set(`${D}.axi.arvalid`, t, 1);
            busPhase = 'addr';
            state = 2;
            break;
          }
          case 'sw': {
            const addr = u(regs[op.rs1] + op.imm);
            r.set(`${D}.axi.awaddr`, t, addr);
            r.set(`${D}.axi.wdata`, t, regs[op.rs2]);
            r.set(`${D}.axi.wstrb`, t, 0b0001);
            r.set(`${D}.axi.awvalid`, t, 1);
            r.set(`${D}.axi.wvalid`, t, 1);
            busPhase = 'addr';
            state = 2;
            break;
          }
        }
        if (state === 1) {
          pc = next;
          state = 0;
        }
      } else if (state === 2) {
        // MEM: the slave takes one cycle to accept and one to respond
        const op = PROGRAM[pc / 4];
        if (op.k === 'sw') {
          if (busPhase === 'addr') {
            r.set(`${D}.axi.awready`, t, 1);
            r.set(`${D}.axi.wready`, t, 1);
            busPhase = 'resp';
          } else {
            r.set(`${D}.axi.awvalid`, t, 0);
            r.set(`${D}.axi.wvalid`, t, 0);
            r.set(`${D}.axi.awready`, t, 0);
            r.set(`${D}.axi.wready`, t, 0);
            r.set(`${D}.axi.bvalid`, t, 1);
            r.set(`${D}.axi.bvalid`, t + CLK_PERIOD, 0);
            if (fifo.length < FIFO_DEPTH) {
              fifo.push(regs[op.rs2] & 0xff);
              r.set(`${D}.uart0.wptr`, t, gray(++wptr));
            }
            else overflowAt ??= t; // the byte is lost, and the RTL's assertion fires
            busPhase = 'idle';
            state = 3;
          }
        } else if (op.k === 'lw' || op.k === 'lbu') {
          if (busPhase === 'addr') {
            r.set(`${D}.axi.arready`, t, 1);
            busPhase = 'resp';
          } else {
            const addr = u(regs[op.rs1] + op.imm);
            let data: number;
            if (addr >= RAM_BASE && addr < RAM_BASE + 0x1000) {
              const off = addr - RAM_BASE;
              const word = off & ~3;
              data = 0;
              for (let b = 0; b < 4; b++) data |= (ram[word + b] ?? 0) << (8 * b);
              data = u(data);
              regs[op.rd] = op.k === 'lbu' ? (data >>> (8 * (off & 3))) & 0xff : data;
            } else {
              // UART STATUS: bit 0 TX full, bit 1 TX busy, bits 6:4 the FIFO level. The bug the page's
              // terminal finds: full compares the level with DEPTH + 1, so it never rises and the
              // firmware writes into a full FIFO.
              data = (fifo.length === FIFO_DEPTH + 1 ? 1 : 0) | (uState ? 2 : 0) | (fifo.length << 4);
              regs[op.rd] = data;
            }
            r.set(`${D}.axi.arvalid`, t, 0);
            r.set(`${D}.axi.arready`, t, 0);
            r.set(`${D}.axi.rdata`, t, data);
            r.set(`${D}.axi.rvalid`, t, 1);
            r.set(`${D}.axi.rvalid`, t + CLK_PERIOD, 0);
            busPhase = 'idle';
            state = 3;
          }
        }
      } else {
        // WB
        pc = pc + 4;
        state = 0;
      }
      r.set(`${D}.cpu.pc`, t, pc);
      r.set(`${D}.cpu.state`, t, state);
      r.set(`${D}.cpu.a1`, t, regs[X.a1]);
      r.set(`${D}.cpu.a2`, t, regs[X.a2]);
    }

    // uart transmitter
    if (!rst) {
      if (uState === 0) {
        if (fifo.length) {
          shift = fifo.shift()!;
          r.set(`${D}.uart0.rptr`, t, gray(++rptr));
          r.set(`${D}.uart0.shift`, t, shift);
          uState = 1;
          uCount = 0;
          r.set(`${D}.uart0.tx`, t, 0);
        }
      } else if (++uCount === CLKS_PER_BIT) {
        uCount = 0;
        if (uState === 1) {
          uState = 2;
          uBit = 0;
          r.set(`${D}.uart0.tx`, t, shift & 1);
        } else if (uState === 2) {
          uBit++;
          if (uBit < 8) r.set(`${D}.uart0.tx`, t, (shift >> uBit) & 1);
          else {
            uState = 3;
            r.set(`${D}.uart0.tx`, t, 1);
          }
        } else {
          uState = 0;
        }
      }
      r.set(`${D}.uart0.state`, t, uState);
      r.set(`${D}.uart0.tx_busy`, t, uState ? 1 : 0);
      r.set(`${D}.uart0.tx_level`, t, fifo.length);
    }

    // adc
    if (!rst && n % 2 === 0) {
      adcPhase += (2 * Math.PI * 0.625e6 * 2 * CLK_PERIOD) / 1e9;
      const noise = Math.sin(n * 12.9898) * 43758.5453;
      const v =
        2048 + 1400 * Math.sin(adcPhase) + 260 * Math.sin(3 * adcPhase + 0.6) + (noise - Math.floor(noise) - 0.5) * 24;
      r.set(`${D}.adc0.dout`, t, Math.max(0, Math.min(4095, Math.round(v))));
      r.set(`${D}.adc0.valid`, t, 1);
      r.set(`${D}.adc0.valid`, t + CLK_PERIOD, 0);
    }

    // spi flash read, mode 0, sclk at a quarter of clk
    const k = n - SPI_START;
    const spiCycles = (8 + SPI_BYTES.length * 8) * 4;
    if (k === 0) r.set(`${D}.spi0.cs_n`, t, 0);
    if (k >= 0 && k < spiCycles) {
      const bit = Math.floor(k / 4);
      const phase = k % 4;
      if (phase === 2) r.set(`${D}.spi0.sclk`, t, 1);
      if (phase === 0) {
        r.set(`${D}.spi0.sclk`, t, 0);
        r.set(`${D}.spi0.mosi`, t, bit < 8 ? (SPI_CMD >> (7 - bit)) & 1 : 0);
        if (bit < 8) r.set(`${D}.spi0.miso`, t, 'z');
        else {
          const byte = SPI_BYTES[Math.floor((bit - 8) / 8)];
          r.set(`${D}.spi0.miso`, t, (byte >> (7 - ((bit - 8) % 8))) & 1);
        }
      }
    }
    if (k === spiCycles) {
      r.set(`${D}.spi0.cs_n`, t, 1);
      r.set(`${D}.spi0.sclk`, t, 0);
      r.set(`${D}.spi0.miso`, t, 'z');
    }

    // a supply sense the bench reads as a real
    if (n % 25 === 0) {
      const busy = r.signals.get(`${D}.uart0.tx_busy`)!.changes.at(-1)![1] === 1;
      r.set(`${P}.vdd_sense`, t, Math.round((3.3 - (busy ? 0.012 : 0) + Math.sin(n / 9) * 0.004) * 1e4) / 1e4);
    }
  }
  return r.signals;
}

let cache: Map<string, Signal> | null = null;
let overflowAt: number | undefined;

/** The clock edge where the firmware first wrote into the full TX FIFO and the byte was lost. */
export function overflowTime(): number {
  signals();
  return overflowAt!;
}

export function signals(): Map<string, Signal> {
  return (cache ??= simulate());
}

// signals the page derives from the dump, such as a decoder's rows (decode.ts): drawn like the rest, but
// never in the dump's scope tree or its VCD
const derived = new Map<string, Signal>();

export function addDerived(s: Signal): Signal {
  derived.set(s.path, s);
  return s;
}

export function signal(path: string): Signal {
  const s = signals().get(path) ?? derived.get(path);
  if (!s) throw new Error(`no signal ${path}`);
  return s;
}

/** The value a signal holds at time t. */
export function valueAt(s: Signal, t: number): Val {
  let lo = 0, hi = s.changes.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (s.changes[mid][0] <= t) lo = mid;
    else hi = mid - 1;
  }
  return s.changes[lo][1];
}
