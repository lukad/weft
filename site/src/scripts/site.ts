// The page's behaviour, bundled by Astro: the phone menu, the rolling figures in #speed and a clean
// copy from a command line. The hero's entrance is CSS (base.css). Without script the page stands as
// written, and under reduced motion nothing moves.
const reduced = () => matchMedia('(prefers-reduced-motion: reduce)').matches;

/** The phone menu: the toggle opens the sheet, and Escape, a tap on a link in it or a window that
 *  grows past the phone layout closes it. */
function menu() {
  const nav = document.querySelector<HTMLElement>('.nav');
  const toggle = nav?.querySelector<HTMLButtonElement>('.nav__toggle');
  if (!nav || !toggle) return;
  const icon = (d: string) =>
    `<svg width="18" height="18" viewBox="0 0 18 18" aria-hidden="true"><path d="${d}" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>`;
  const bars = icon('M2 5h14M2 13h14');
  const cross = icon('M4 4l10 10M14 4L4 14');
  const isOpen = () => nav.classList.contains('is-open');
  const set = (open: boolean) => {
    nav.classList.toggle('is-open', open);
    document.body.classList.toggle('nav-locked', open);
    toggle.setAttribute('aria-expanded', String(open));
    toggle.innerHTML = open ? cross : bars;
  };
  toggle.addEventListener('click', () => set(!isOpen()));
  nav.addEventListener('click', (e) => {
    if (isOpen() && (e.target as Element).closest('a[href]')) set(false);
  });
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || !isOpen()) return;
    set(false);
    toggle.focus();
  });
  matchMedia('(min-width: 1024px)').addEventListener('change', (e) => e.matches && set(false));
}

/** #speed's figures roll once like an odometer when 40% of the row is on screen, and stop on the
 *  figure the HTML holds. Every strip starts and ends on its digit, so at rest the row reads as
 *  written. The digits further right turn more. A phone and reduced motion keep the figures still. */
function roll() {
  const row = document.querySelector<HTMLElement>('[data-roll]');
  const still = '(max-width: 639px), (pointer: coarse) and (max-height: 499px) and (max-width: 959px)';
  if (!row || reduced() || matchMedia(still).matches) return;
  const figures = [...row.querySelectorAll<HTMLElement>('.t-stat')].map((el) => {
    const text = el.textContent!.trim();
    const strips: { strip: HTMLElement; turns: number }[] = [];
    const cells = [...text].map((ch) => {
      const cell = document.createElement('span');
      cell.setAttribute('aria-hidden', 'true');
      if (!/\d/.test(ch)) {
        cell.className = 'roll__ch';
        cell.textContent = ch;
        return cell;
      }
      const turns = Math.min(4, 1 + strips.length);
      const strip = document.createElement('span');
      strip.className = 'roll__strip';
      for (let d = 0; d <= turns * 10; d++) {
        const digit = document.createElement('span');
        digit.textContent = String((+ch + d) % 10);
        strip.append(digit);
      }
      cell.className = 'roll__col';
      cell.append(strip);
      strips.push({ strip, turns });
      return cell;
    });
    // a dd may not carry aria-label, so screen readers get the figure as hidden text instead
    const label = document.createElement('span');
    label.className = 'roll__text';
    label.textContent = text;
    el.classList.add('roll');
    el.replaceChildren(label, ...cells);
    return strips;
  });
  const run = () =>
    figures.forEach((strips, n) =>
      strips.forEach(({ strip, turns }, c) => {
        const timing = { duration: 1400 + c * 140, delay: n * 90, easing: 'cubic-bezier(.2, .8, .2, 1)', fill: 'forwards' as const };
        const a = strip.animate([{ transform: 'none' }, { transform: `translateY(${-turns * 10}em)` }], timing);
        // the last digit of a strip is its first, so ending the animation changes nothing on screen
        a.finished.then(() => a.cancel(), () => {});
      }),
    );
  const io = new IntersectionObserver(
    (entries) => {
      if (!entries.some((e) => e.intersectionRatio >= 0.4)) return;
      io.disconnect();
      run();
    },
    { threshold: 0.4 },
  );
  io.observe(row);
}

/** A copy from a [data-trim-copy] block (a command to paste in a terminal) leaves out the whitespace
 *  and line break a triple click takes at either end. */
function trimCopy() {
  document.addEventListener('copy', (e) => {
    const sel = getSelection();
    const node = sel?.anchorNode;
    const el = node?.nodeType === 1 ? (node as Element) : node?.parentElement;
    if (!sel || sel.isCollapsed || !el?.closest('[data-trim-copy]')) return;
    e.clipboardData?.setData('text/plain', sel.toString().trim());
    e.preventDefault();
  });
}

menu();
roll();
trimCopy();
