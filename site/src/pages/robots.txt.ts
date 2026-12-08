import type { APIRoute } from 'astro';
import { origin } from '../lib/pages';

// @astrojs/sitemap writes sitemap-index.xml, which names the sitemap files with the pages.
export const GET: APIRoute = ({ site, url }) => {
  const sitemap = new URL('/sitemap-index.xml', origin(site, url)).href;
  const body = `User-agent: *\nAllow: /\n\nSitemap: ${sitemap}\n`;
  return new Response(body, { headers: { 'Content-Type': 'text/plain; charset=utf-8' } });
};
