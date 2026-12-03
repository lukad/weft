import { defineConfig } from 'astro/config';

// A fully static build: `bun run build` writes plain files to dist/, served at the root of the host. On
// GitHub Pages, site.yml passes the address from the Pages settings for the canonical URL and the
// sitemap. The page inlines its CSS, so no stylesheet request holds up the first paint.
export default defineConfig({
  site: process.env.SITE_ORIGIN || undefined,
  output: 'static',
  trailingSlash: 'always',
  build: { format: 'directory', inlineStylesheets: 'always' },
  devToolbar: { enabled: false },
});
