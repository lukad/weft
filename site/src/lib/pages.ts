// Where the site is served: the address site.yml passes in, or the dev server's own when it passes
// none, so a local build still writes absolute URLs.
export const origin = (site: URL | undefined, url: URL) => site ?? url.origin;
