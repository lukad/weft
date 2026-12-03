// The views the pages show, as Weft would hold them: rows by full path, each with its format.
// Colours are given out in order as Weft does when signals are added (purple is left out).
import type { Row, Marker } from '../lib/wave';
import { overflowTime } from './sim';

const T = 'TOP.tb_soc';
const D = `${T}.dut`;

type Spec = Omit<Row, 'color'> & { color?: number };

function colour(specs: Spec[]): Row[] {
  let i = 0;
  return specs.map((s) => {
    if (s.group || s.color !== undefined) return { ...s, color: s.color ?? 7 } as Row;
    return { ...s, color: i++ % 6 } as Row;
  });
}

/** The whole bench: the CPU fetching, an AXI write to the UART, the byte going out on tx. */
export const BENCH: Row[] = colour([
  { path: `${T}.clk` },
  { path: `${T}.rst_n` },
  { path: `${D}.cpu`, label: 'cpu', group: true, color: 0 },
  { path: `${D}.cpu.pc`, radix: 'hex', indent: 1 },
  { path: `${D}.cpu.instr`, radix: 'hex', indent: 1 },
  { path: `${D}.cpu.state`, radix: 'enum', indent: 1 },
  { path: `${D}.axi`, label: 'axi', group: true, color: 1 },
  { path: `${D}.axi.awvalid`, indent: 1 },
  { path: `${D}.axi.awready`, indent: 1 },
  { path: `${D}.axi.awaddr`, radix: 'hex', indent: 1 },
  { path: `${D}.axi.wdata`, radix: 'ascii', indent: 1 },
  { path: `${D}.axi.bvalid`, indent: 1 },
  { path: `${D}.axi.araddr`, radix: 'hex', indent: 1 },
  { path: `${D}.axi.rdata`, radix: 'hex', indent: 1 },
  { path: `${D}.uart0`, label: 'uart0', group: true, color: 2 },
  { path: `${D}.uart0.tx`, indent: 1 },
  { path: `${D}.uart0.state`, radix: 'enum', indent: 1 },
  { path: `${D}.uart0.shift`, radix: 'ascii', indent: 1 },
  { path: `${D}.uart0.tx_level`, radix: 'dec', indent: 1 },
  { path: `${D}.adc0.dout`, radix: 'dec', analog: true, units: 3 },
  { path: `${D}.spi0.cs_n` },
  { path: `${D}.spi0.sclk` },
  { path: `${D}.spi0.mosi` },
  { path: `${D}.spi0.miso` },
  { path: `${T}.vdd_sense`, analog: true, units: 2 },
]);

export const RADIX: Row[] = colour([
  { path: `${D}.uart0.shift`, radix: 'hex', color: 0 },
  { path: `${D}.uart0.shift`, radix: 'bin', color: 0 },
  { path: `${D}.uart0.shift`, radix: 'ascii', color: 0 },
  { path: `${D}.uart0.state`, radix: 'enum', color: 1 },
  { path: `${D}.uart0.tx_level`, radix: 'dec', color: 2 },
  { path: `${D}.adc0.dout`, radix: 'dec', analog: true, units: 3, color: 3 },
  { path: `${D}.adc0.dout`, radix: 'signed', color: 3 },
  { path: `${D}.cpu.pc`, radix: 'hex', color: 5 },
  { path: `${D}.axi.wdata`, radix: 'ascii', color: 0 },
  { path: `${D}.axi.araddr`, radix: 'hex', color: 1 },
  { path: `${D}.axi.rdata`, radix: 'hex', color: 2 },
  { path: `${D}.cpu.a1`, radix: 'hex', color: 3 },
  { path: `${D}.cpu.a2`, radix: 'ascii', color: 4 },
]);

/** The tone the ADC samples, stepped and interpolated, and the supply as a real. */
export const ANALOG: Row[] = [
  { path: `${D}.adc0.dout`, radix: 'dec', analog: true, units: 5, color: 3 },
  { path: `${D}.adc0.dout`, radix: 'dec', analog: 'interp', units: 5, color: 1 },
  { path: `${D}.adc0.valid`, color: 0 },
  { path: `${T}.vdd_sense`, analog: true, units: 4, color: 2 },
  { path: `${D}.adc0.dout`, radix: 'dec', color: 3 },
  { path: `${T}.clk`, color: 4 },
];

/** Markers as `weft marker` sets them: the first AXI write, the flash read, the TX FIFO overflow. */
export const M_WRITE: Marker = { t: 470, name: 'write' };
export const M_FLASH: Marker = { t: 810, name: 'flash' };
export const M_OVERFLOW: Marker = { t: overflowTime(), name: 'overflow' };

/** The first byte from the write to the wire, with the flash read starting beside it. */
export const MARK: Row[] = colour([
  { path: `${T}.clk` },
  { path: `${D}.axi.awvalid` },
  { path: `${D}.axi.awready` },
  { path: `${D}.axi.wdata`, radix: 'ascii' },
  { path: `${D}.axi.bvalid` },
  { path: `${D}.uart0.state`, radix: 'enum' },
  { path: `${D}.uart0.shift`, radix: 'ascii' },
  { path: `${D}.uart0.tx` },
  { path: `${D}.uart0.tx_level`, radix: 'dec' },
  { path: `${D}.spi0.cs_n` },
  { path: `${D}.spi0.sclk` },
  { path: `${D}.spi0.mosi` },
  { path: `${D}.spi0.miso` },
]);

/** The whole run zoomed out. */
export const WHOLE: Row[] = colour([
  { path: `${T}.clk` },
  { path: `${T}.rst_n` },
  { path: `${D}.cpu.pc`, radix: 'hex' },
  { path: `${D}.cpu.a1`, radix: 'hex' },
  { path: `${D}.axi.awvalid` },
  { path: `${D}.axi.wdata`, radix: 'ascii' },
  { path: `${D}.axi.araddr`, radix: 'hex' },
  { path: `${D}.uart0.tx` },
  { path: `${D}.uart0.state`, radix: 'enum' },
  { path: `${D}.uart0.shift`, radix: 'ascii' },
  { path: `${D}.uart0.tx_level`, radix: 'dec' },
  { path: `${D}.adc0.dout`, radix: 'dec', analog: true, units: 3 },
  { path: `${D}.spi0.cs_n` },
  { path: `${D}.spi0.sclk` },
  { path: `${D}.spi0.mosi` },
  { path: `${D}.spi0.miso` },
  { path: `${T}.vdd_sense`, analog: true, units: 2 },
  { path: `${D}.adc0.valid` },
  { path: `${D}.uart0.tx_busy` },
]);

/** The view the terminal left on the overflow, as it stands after the next run's reload. */
export const SAVED: Row[] = colour([
  { path: `${T}.clk` },
  { path: `${D}.cpu.pc`, radix: 'hex' },
  { path: `${D}.axi`, label: 'axi', group: true, color: 1 },
  { path: `${D}.axi.awvalid`, indent: 1 },
  { path: `${D}.axi.wdata`, radix: 'ascii', indent: 1 },
  { path: `${D}.axi.bvalid`, indent: 1 },
  { path: `${D}.axi.araddr`, radix: 'hex', indent: 1 },
  { path: `${D}.axi.rdata`, radix: 'hex', indent: 1 },
  { path: `${D}.uart0`, label: 'uart0', group: true, color: 2 },
  { path: `${D}.uart0.tx_level`, radix: 'dec', indent: 1 },
  { path: `${D}.uart0.tx_busy`, indent: 1 },
  { path: `${D}.uart0.state`, radix: 'enum', indent: 1 },
  { path: `${D}.uart0.shift`, radix: 'ascii', indent: 1 },
  { path: `${D}.uart0.tx`, indent: 1 },
  { path: `${D}.adc0.dout`, radix: 'dec', analog: true, units: 3 },
]);
