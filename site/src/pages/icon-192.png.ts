import type { APIRoute } from 'astro';
import { favicon, png } from '../lib/icon';

export const GET: APIRoute = async () =>
  new Response(new Uint8Array(await png(favicon, 192)), { headers: { 'Content-Type': 'image/png' } });
