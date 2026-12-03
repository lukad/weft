import type { APIRoute } from 'astro';
import { origin, pageUrls } from '../lib/pages';

export const GET: APIRoute = ({ site, url }) => {
  const urls = pageUrls(origin(site, url))
    .map((loc) => `  <url><loc>${loc}</loc></url>`)
    .join('\n');
  const body = `<?xml version="1.0" encoding="UTF-8"?>
<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
${urls}
</urlset>
`;
  return new Response(body, { headers: { 'Content-Type': 'application/xml; charset=utf-8' } });
};
