import type { APIRoute } from 'astro';
import { png, tile } from '../lib/icon';

export const GET: APIRoute = async () =>
  new Response(new Uint8Array(await png(tile, 180)), { headers: { 'Content-Type': 'image/png' } });
