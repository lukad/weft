import { defineConfig } from 'astro/config';
import { satteri } from '@astrojs/markdown-satteri';
import sitemap from '@astrojs/sitemap';
import starlight from '@astrojs/starlight';
import { UMAMI } from './src/data/umami.ts';
import { weftUi } from './src/lib/markdown-ui.ts';

const REPO = 'https://github.com/lukad/weft';

// A fully static build: `bun run build` writes plain files to dist/, served at the root of the host. On
// GitHub Pages, site.yml passes the address from the Pages settings for the canonical URL and the
// sitemap. The pages inline their CSS, so no stylesheet request holds up the first paint.
//
// The homepage is src/pages/index.astro. The docs under /docs/ are Starlight's, written in
// src/content/docs/docs/. Starlight also turns on prefetching of every link, for the homepage too.
export default defineConfig({
  site: process.env.SITE_ORIGIN || undefined,
  output: 'static',
  trailingSlash: 'always',
  build: { format: 'directory', inlineStylesheets: 'always' },
  devToolbar: { enabled: false },
  // Keys, menu paths and other names from Weft's interface in the docs, see src/lib/markdown-ui.ts.
  markdown: { processor: satteri({ mdastPlugins: [weftUi()] }) },
  integrations: [
    // Named here, Starlight leaves the sitemap to it. Without SITE_ORIGIN it writes none.
    sitemap(),
    starlight({
      title: 'Weft',
      description: 'How to use Weft, the waveform viewer for VCD, FST and GHW files.',
      favicon: '/favicon.svg',
      head: [
        { tag: 'link', attrs: { rel: 'icon', href: '/favicon.ico', sizes: '48x48' } },
        { tag: 'link', attrs: { rel: 'apple-touch-icon', href: '/apple-touch-icon.png' } },
        { tag: 'script', attrs: { async: true, src: UMAMI.src, 'data-website-id': UMAMI.id } },
      ],
      social: [{ icon: 'github', label: 'GitHub', href: REPO }],
      editLink: { baseUrl: `${REPO}/edit/main/site/` },
      customCss: ['./src/styles/fonts.css', './src/styles/docs.css'],
      // Code blocks are highlighted at build time. Their styles go into the page too: as a stylesheet
      // linked from the body they arrived after the first paint, which showed the code plain for a moment.
      expressiveCode: { emitExternalStylesheet: false },
      components: { SiteTitle: './src/components/DocsTitle.astro' },
      sidebar: [
        {
          label: 'Start',
          items: [
            { label: 'Introduction', link: '/docs/' },
            'docs/install',
            'docs/gtkwave',
          ],
        },
        { label: 'Reading waveforms', items: ['docs/navigate', 'docs/controls', 'docs/settings'] },
        {
          label: 'Value names',
          items: ['docs/value-maps', 'docs/value-filters', 'docs/project-file', 'docs/folder-trust'],
        },
        { label: 'Decoders', items: ['docs/decoders', 'docs/decoder-programs'] },
        { label: 'Scripting', items: ['docs/command-line', 'docs/socket', 'docs/view-files'] },
        { label: 'Development', items: ['docs/building'] },
      ],
    }),
  ],
});
