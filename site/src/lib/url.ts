// A path under the site's base, so a link works at the root of a domain and under /weft/ on
// GitHub Pages: at('/favicon.svg') is /weft/favicon.svg there.
export const at = (path: string) => import.meta.env.BASE_URL.replace(/\/$/, '') + path;
