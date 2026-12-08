# Weft homepage

A fully static site built with [Astro](https://astro.build) and [Bun](https://bun.sh): the homepage in
`src/pages/index.astro` and the docs under `/docs/`, light stone and blueprint blue, or graphite when the
browser asks for dark.

## Commands

```sh
bun install          # once
bun run dev          # local server with reload
bun run build        # static site in dist/
bun run preview      # serve dist/
bun run vcd          # write the simulated test bench to a VCD file (see scripts/write-vcd.ts)
bun run fonts        # cut the fonts in src/fonts/ again (see Fonts)
```

The version, download links, file names and sizes come from the latest GitHub release, which
`src/data/release.ts` fetches on every build and when the dev server starts. Nothing about the release
is kept in git, so after a Weft release the site only needs a rebuild, which `release.yml` starts. A build fails when GitHub does
not answer or the release lacks a file the page links to. The dev server falls back to the last answer
it got. Set `GITHUB_TOKEN` to lift GitHub's limit of 60 unauthenticated requests an hour.

## Deploying

GitHub Pages, through `.github/workflows/site.yml`. It builds and deploys the site on every push to
main that changes `site/`, and `release.yml` starts it once a stable release is out, so the download
links follow the new tag. It can also be run by hand from the Actions tab. Pages must use GitHub
Actions as its source (Settings, Pages).

The site is served at the root of its host. The workflow passes the address from the Pages settings to
the build as `SITE_ORIGIN`, and the canonical URL follows it.

`public/share.png` is the link preview (`og:image`), 1200x630: the hero's Weft window in the dark theme
with the text above it hidden, captured at twice the size and scaled down. Capture it again when the
window's look changes.

`@astrojs/sitemap` writes `sitemap-index.xml` and the sitemap it names, with every page, docs included,
so a new page needs no extra step. It needs `SITE_ORIGIN` and writes nothing without it.
`src/pages/robots.txt.ts` points at it.

## Docs

The docs are [Starlight](https://starlight.astro.build). Each page is a Markdown file in
`src/content/docs/docs/`, served at `/docs/NAME/`, and the sidebar in `astro.config.mjs` lists them in
order, so a new page needs a line there. Link between pages by their address, like `/docs/decoders/`.
Their text began as the sections of the repository's README.

Weft's own interface gets markup of its own, from `src/lib/markdown-ui.ts`:

```md
:kbd[Cmd+Shift+F], :kbd[F3]          keys, a cap for each, with alternatives separated by commas
:menu[File > Load Value Filter...]   a menu path, its items joined by chevrons
:ui[Locate Dump File...]             a button, a menu item, a dialog or a field
:::pair                              two code blocks side by side, like a program's input and answer
```

Take the labels from the app's source (`src/menus.rs` and the dialogs in `src/ui/`) rather than from
memory. A label ending in `...` shows a real ellipsis.

- `src/styles/docs.css` gives Starlight the homepage's fonts and palette. Starlight's theme menu sets
  light or dark, and Auto follows the browser as the homepage does.
- `src/components/DocsTitle.astro` replaces Starlight's header title: the app icon and Weft, back to
  the homepage, then a link to the start of the docs.
- Search is Pagefind's, built into `dist/pagefind/` with the site, so it works in `bun run build` and
  `bun run preview` but not in `bun run dev`.
- Code blocks are Expressive Code's, highlighted at build time, with their styles inlined into the page
  (`emitExternalStylesheet: false`). Astro keeps rendered Markdown in `node_modules/.astro`, so after a
  change to the Markdown settings, delete it and restart `bun run dev`.
- Starlight's 404 page is the whole site's.
- Starlight turns on Astro's prefetching of every link, the homepage's included.

## Fonts

The pages load nothing from another site except the visitor count (`src/data/umami.ts`). Geist and
Geist Mono (SIL OFL 1.1, `src/fonts/OFL.txt`) are served with them from `src/fonts/`, cut down by
`scripts/fonts.ts` to printable ASCII, the few other characters the copy uses and the weights the pages
set (400 to 700, Mono 400 to 500): 15 KB and 11 KB. The docs' Markdown turns straight quotes into curly
ones, so `CHARS` has those too. The script takes the variable fonts from a pinned google/fonts commit and
needs HarfBuzz's `hb-subset` (`brew install harfbuzz`). `bun run build` ends with
`bun scripts/fonts.ts check`, which fails when a page shows a character the fonts lack. Add it to `CHARS`
in the script and run `bun run fonts`.

## How the screenshots are made

The pictures of Weft are not screenshots: they are HTML and SVG drawn at build time from a small
simulated SoC test bench in `src/data/sim.ts` (an RV32I core writing a string over AXI4-Lite to a
UART, an ADC sampling a tone, an SPI flash read). `src/lib/wave.ts` draws the lanes, markers, cursor
and baseline the way Weft's `src/ui/paint.rs` does, and `src/components/WeftWindow.astro` and its
siblings draw the window (its browser shows the scope tree, or the hits of a search from
`src/lib/search.ts`), the Format menu and the terminal. `src/data/decode.ts` decodes the run's UART and
SPI by the rules of weft-core's `derive/`, and holds the register map and the disassembler names the
value name pictures show. `CodeFile`, `FilterIo` and `TrustDialog` draw a map or `weft.toml`, a filter's
stdin and stdout, and the Restricted Mode dialog. `src/data/views.ts` holds the rows and
markers each picture shows. Each picture holds more rows than a laptop screen shows, so a tall screen
gets signals all the way down instead of an empty window; the frames stop under the last row on a
screen taller still.

A phone gets a copy of each wave picture of its own (`.p-phone`, shown under 640px wide in place of
the `.p-desk` one): the same view zoomed in so what its card is about lands in the first 170px of
lanes, without the format tags, and with only the top rows the phone panel shows. `phone()` and
`top()` in `index.astro` build them. Every phone picture fills its box, 16px in from both sides of its
panel: the lanes are drawn 460px wide, enough for a 639px screen, but the cursor pill, the marker
flags, the baseline's delta and the value labels that start there are laid out in the lanes a 360px
screen shows (`box`, the `seen` width in `wave.ts`), as Weft lays them out in a narrow window, so no
phone cuts a chip. The zoomed-out run can't run past its end, so it comes in bands of screen widths,
each fit to its widest screen (`wholeBands`). The search window keeps its desktop width and its own
rounded box cuts it. Check a new picture from 360 to 639px wide.

Every colour is a CSS variable from `themeCss()` in `wave.ts`, filled from Weft's light and dark
themes (`src/theme.rs`), so the pictures follow the page's light or dark mode with no second copy.

## Layout

- `src/pages/index.astro`: the page. The comment at the top of its body lists its look and section plan.
- `src/layouts/Page.astro`: the shared head (share tags, fonts, the wave colours) and the page's script.
- `src/components/`: the Weft window and its pieces, downloads, questions, footer links.
- `src/styles/base.css`: tokens, grid, type, buttons, nav, sections, cards, hover motion and the hero's
  entrance. It began as the design kit (tasteskill) and keeps only the rules this page matches, so a
  new element may need a rule of its own.
- `src/styles/palette.css`: the light and dark palettes, imported after `base.css`.
- `src/styles/fonts.css` and `src/fonts/`: the two fonts and their licence.
- `src/styles/`: also the page CSS, the window, terminal and downloads.
- `src/scripts/site.ts`: the page's one script: the phone menu, the hero's entrance, the rolling
  figures in #speed and the trimmed copy of a command.
- `src/icons/`: one-colour platform marks (Simple Icons and SVG Logos, CC0), inlined so they take the
  text colour. `credits.json` says where each one comes from.
- `src/assets/app-icon.svg`: a symlink to `assets/icon/weft.svg`, the app icon's single source.
  The page's logo is that file as is. `src/lib/icon.ts` makes the favicons from it: a round badge (the
  body as a disc that fills the canvas, the weave at 90%), because Google shows a favicon on a white
  disc, where a square tile looks cut off. `src/pages/favicon.svg.ts` serves the badge, and
  `favicon.ico.ts` and `icon-192.png.ts` render it with sharp, for Google's favicon crawler and the
  clients that skip SVG. `apple-touch-icon.png.ts` renders the rounded body edge to edge instead, since
  iOS rounds the corners itself.
