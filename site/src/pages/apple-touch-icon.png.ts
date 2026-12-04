import type { APIRoute } from 'astro';
import { touchPng } from '../lib/icon';

export const GET: APIRoute = async () =>
  new Response(new Uint8Array(await touchPng(180)), { headers: { 'Content-Type': 'image/png' } });
