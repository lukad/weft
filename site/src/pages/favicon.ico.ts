import type { APIRoute } from 'astro';
import { ico } from '../lib/icon';

export const GET: APIRoute = async () =>
  new Response(await ico([16, 32, 48]), { headers: { 'Content-Type': 'image/x-icon' } });
