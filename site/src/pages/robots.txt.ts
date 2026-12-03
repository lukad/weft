import type { APIRoute } from 'astro';
import { origin } from '../lib/pages';

export const GET: APIRoute = ({ site, url }) => {
  const sitemap = new URL('/sitemap.xml', origin(site, url)).href;
  const body = `User-agent: *\nAllow: /\n\nSitemap: ${sitemap}\n`;
  return new Response(body, { headers: { 'Content-Type': 'text/plain; charset=utf-8' } });
};
