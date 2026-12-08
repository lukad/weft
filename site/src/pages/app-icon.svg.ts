import type { APIRoute } from 'astro';
import { appIcon } from '../lib/icon';

// The app icon as is, margin included, for the page's logo. An endpoint rather than an asset import:
// the file is a symlink out of site/, which the dev server refuses to serve.
export const GET: APIRoute = () => new Response(appIcon, { headers: { 'Content-Type': 'image/svg+xml' } });
