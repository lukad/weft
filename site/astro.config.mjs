import { defineConfig } from 'astro/config';

// A fully static build: `bun run build` writes plain files to dist/. On GitHub Pages, site.yml passes
// the address from the Pages settings, so the site works under /weft/ as well as on its own domain.
// Locally the site is served at /. The page inlines its CSS, so no stylesheet request holds up the first
// paint.
export default defineConfig({
  site: process.env.SITE_ORIGIN || undefined,
  base: process.env.SITE_BASE || undefined,
  output: 'static',
  trailingSlash: 'always',
  build: { format: 'directory', inlineStylesheets: 'always' },
  devToolbar: { enabled: false },
});
