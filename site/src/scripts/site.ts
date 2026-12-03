// The page's behaviour, bundled by Astro: the phone menu, the hero's entrance, the rolling figures in
// #speed and a clean copy from a command line. Without script the page stands as written, and under
// reduced motion nothing moves.
const html = document.documentElement;
const reduced = () => matchMedia('(prefers-reduced-motion: reduce)').matches;
const EASE = 'cubic-bezier(.22, 1, .36, 1)';

/** The hero enters once: the h1 rises, then the lead, each button and the proof line fade up 60 ms
 *  apart while the window settles by CSS (base.css). The head line's html.m-enter hides the words
 *  until this runs, and its 700 ms mark (m-enter-done) shows them by CSS when this file is late. */
function enter() {
  const hero = document.querySelector<HTMLElement>('.hero[data-enter]');
  const h1 = hero?.querySelector('h1');
  if (!hero || !h1) return;
  const done = (still = false) => {
    if (still) hero.classList.add('is-still');
    hero.classList.add('is-entered');
  };
  const late = () => setTimeout(done, 1150);
  if (!html.classList.contains('m-enter') || reduced() || hero.getBoundingClientRect().bottom < 0) return done(true);
  if (html.classList.contains('m-enter-done')) return late();
  const anims: Animation[] = [];
  let over = false;
  const finish = () => {
    if (over) return;
    over = true;
    anims.forEach((a) => a.cancel());
    hero.classList.remove('is-entering');
    done();
  };
  // the fonts first, 250 ms at most, so the h1 does not rise in the fallback face
  Promise.race([document.fonts.ready, new Promise((r) => setTimeout(r, 250))]).then(() => {
    if (html.classList.contains('m-enter-done')) {
      over = true;
      return late();
    }
    hero.classList.add('is-entering');
    const rise = { duration: 700, delay: 80, easing: EASE, fill: 'both' as const };
    anims.push(h1.animate([{ transform: 'translateY(.35em)', opacity: 0 }, { transform: 'none', opacity: 1 }], rise));
    hero.querySelectorAll('.hero__lead, .hero__side .btn, .hero__proof').forEach((el, k) => {
      const t = { duration: 520, delay: 300 + Math.min(k, 6) * 60, easing: EASE, fill: 'both' as const };
      anims.push(
        el.animate([{ opacity: 0 }, { opacity: 1 }], t),
        el.animate([{ transform: 'translateY(12px)' }, { transform: 'none' }], { ...t, composite: 'add' }),
      );
    });
    // the window settles by CSS over 1.1 s, and the hero is done when both are through
    Promise.all([...anims.map((a) => a.finished), new Promise((r) => setTimeout(r, 1150))]).then(finish, finish);
  });
  setTimeout(finish, 2400);
}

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
    el.setAttribute('aria-label', text);
    el.classList.add('roll');
    el.replaceChildren(...cells);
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

enter();
menu();
roll();
trimCopy();
