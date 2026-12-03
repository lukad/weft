// Writes the page's simulation as a VCD file, to open in Weft next to the site's drawings:
//   bun scripts/write-vcd.ts [out.vcd]
import { signals, type Signal } from '../src/data/sim';

const out = process.argv[2] ?? 'tb_soc.vcd';
const all = [...signals().values()];

// one short identifier per signal, as simulators print them
const ids = new Map<Signal, string>();
all.forEach((s, i) => {
  let n = i, id = '';
  do {
    id += String.fromCharCode(33 + (n % 94));
    n = Math.floor(n / 94);
  } while (n > 0);
  ids.set(s, id);
});

function fmt(s: Signal, v: number | 'x' | 'z'): string {
  const id = ids.get(s)!;
  if (s.width === 0) return `r${v} ${id}`;
  if (s.width === 1) return `${v}${id}`;
  if (v === 'x' || v === 'z') return `b${v} ${id}`;
  return `b${v.toString(2)} ${id}`;
}

const lines: string[] = [
  '$date Wed Dec  2 2026 $end',
  '$version weft site simulation $end',
  '$timescale 1ns $end',
];

// declare scopes from the dotted paths
const tree = new Map<string, Signal[]>();
for (const s of all) {
  const scope = s.path.slice(0, s.path.lastIndexOf('.'));
  if (!tree.has(scope)) tree.set(scope, []);
  tree.get(scope)!.push(s);
}
const scopes = [...tree.keys()].sort();
let open: string[] = [];
for (const scope of scopes) {
  const parts = scope.split('.');
  let common = 0;
  while (common < open.length && open[common] === parts[common]) common++;
  for (let i = open.length; i > common; i--) lines.push('$upscope $end');
  for (let i = common; i < parts.length; i++) lines.push(`$scope module ${parts[i]} $end`);
  open = parts;
  for (const s of tree.get(scope)!) {
    const name = s.path.slice(scope.length + 1);
    if (s.width === 0) lines.push(`$var real 64 ${ids.get(s)} ${name} $end`);
    else lines.push(`$var wire ${s.width} ${ids.get(s)} ${name}${s.width > 1 ? ` [${s.width - 1}:0]` : ''} $end`);
  }
}
for (let i = open.length; i > 0; i--) lines.push('$upscope $end');
lines.push('$enddefinitions $end');

const events = new Map<number, string[]>();
for (const s of all) {
  for (const [t, v] of s.changes) {
    if (!events.has(t)) events.set(t, []);
    events.get(t)!.push(fmt(s, v));
  }
}
for (const t of [...events.keys()].sort((a, b) => a - b)) {
  lines.push(`#${t}`);
  if (t === 0) lines.push('$dumpvars');
  lines.push(...events.get(t)!);
  if (t === 0) lines.push('$end');
}

await Bun.write(out, lines.join('\n') + '\n');
console.log(`wrote ${out}: ${all.length} signals, ${events.size} time steps`);
