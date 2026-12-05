// The signal browser's search, close enough to Weft's fuzzy search (weft-core search.rs) for the
// pictures: the typed letters in order anywhere in the full path, preferring letters right after a
// dot or an underscore. Hits come tightest first.
import { signals, type Signal } from '../data/sim';

function match(path: string, q: string): number[] | null {
  const hits: number[] = [];
  let from = 0;
  for (const ch of q) {
    let best = -1;
    for (let i = from; i < path.length; i++) {
      if (path[i] !== ch) continue;
      if (best < 0) best = i;
      if (i === 0 || path[i - 1] === '.' || path[i - 1] === '_') {
        best = i;
        break;
      }
    }
    if (best < 0) return null;
    hits.push(best);
    from = best + 1;
  }
  return hits;
}

export interface Hit {
  s: Signal;
  hits: number[]; // indices into the full path
}

export function search(query: string, max = 50): Hit[] {
  return [...signals().values()]
    .map((s) => ({ s, hits: match(s.path, query) }))
    .filter((r): r is Hit => r.hits !== null)
    .map((r) => ({ ...r, spread: r.hits[r.hits.length - 1] - r.hits[0] }))
    .sort((a, b) => a.spread - b.spread)
    .slice(0, max);
}
