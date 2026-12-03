// The absolute address of every page in src/pages, for the sitemap. New pages show up here without
// a list to keep: index.astro is its folder, other files get a trailing slash to match
// trailingSlash: 'always'. Dynamic routes ([slug].astro) are left out, since their paths are only
// known to their own getStaticPaths.
export function pageUrls(origin: URL | string): string[] {
  return Object.keys(import.meta.glob('../pages/**/*.astro'))
    .map((file) => file.replace(/^\.\.\/pages/, '').replace(/\.astro$/, ''))
    .filter((path) => !path.includes('['))
    .map((path) => path.replace(/(^|\/)index$/, '$1').replace(/([^/])$/, '$1/'))
    .sort()
    .map((path) => new URL(path, origin).href);
}

// Where the site is served: the address site.yml passes in, or the dev server's own when it passes
// none, so a local build still writes absolute URLs.
export const origin = (site: URL | undefined, url: URL) => site ?? url.origin;
