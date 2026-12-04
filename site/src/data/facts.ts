// What the pages say about Weft, in one place: the release, its files and the links. Every figure
// here comes from the repository (README, CLAUDE.md, the release on GitHub), never from a page.
import { release } from './release';

export const REPO = 'https://github.com/lukad/weft';
export const RELEASES = `${REPO}/releases`;
export const VERSION = release.version;
export const TAG = release.tag;
export const BREW = 'brew install lukad/tap/weft';
export const AUR = 'paru -S weft-bin';

// The load of the stress file from CLAUDE.md, timed by hand on the release and the machine named
// here (it has 64 GB of memory). Time it again before changing a figure: write the file with the
// gen_vcd example, open it in that release and read "loaded in" from the status bar.
export const SPEED = {
  version: '0.1.3',
  machine: 'a MacBook Pro with an M5 Pro',
  file: '720 MB',
  signals: '20,000',
  changes: '50 million',
  load: '500 ms',
  generator: `${REPO}/blob/main/crates/weft-core/examples/gen_vcd.rs`,
};

// A file of the release. The build stops when the release lacks it rather than link to a 404.
function asset(name: string) {
  const bytes = release.assets[name];
  if (bytes === undefined) throw new Error(`Weft ${release.tag} has no ${name} on GitHub`);
  return { name, href: `${RELEASES}/download/${release.tag}/${name}`, size: mb(bytes) };
}

function mb(bytes: number): string {
  return `${(bytes / 1e6).toFixed(1)} MB`;
}

const v = release.version;

export const PLATFORMS = [
  {
    id: 'macos',
    name: 'macOS',
    icon: 'apple',
    needs: 'Apple silicon. Signed and notarized.',
    main: { label: 'Download the DMG', ...asset(`Weft-${v}-macos-arm64.dmg`) },
    other: null as null | { label: string; name: string; href: string; size: string },
  },
  {
    id: 'windows',
    name: 'Windows',
    icon: 'windows',
    needs: 'x64. Installs without admin rights.',
    main: { label: 'Download the installer', ...asset(`Weft-${v}-windows-x64-setup.exe`) },
    other: { label: 'Portable zip', ...asset(`Weft-${v}-windows-x64-portable.zip`) },
  },
  {
    id: 'linux',
    name: 'Linux',
    icon: 'linux',
    needs: 'x86-64 with glibc 2.36 or newer.',
    main: { label: 'Download the AppImage', ...asset(`Weft-${v}-linux-x86_64.AppImage`) },
    other: { label: 'Tarball', ...asset(`weft-${v}-linux-x86_64.tar.gz`) },
  },
];
