// Markdown for the parts of Weft's interface the docs name, as inline directives:
//
//   :kbd[Cmd+Shift+F]                  keys pressed together, each a key cap
//   :menu[File > Load Value Filter...] a menu path, its items joined by chevrons
//   :ui[Locate Dump File...]           a button, a menu item, a dialog or a field
//
// and one container directive, :::pair, for two code blocks side by side, such as what Weft writes to
// a program and what the program answers.
//
// The docs style them in src/styles/docs.css. Directives this plugin does not know are left to
// Starlight, whose asides are container directives.
import type { MdastPluginDefinition } from 'satteri';

const escape = (s: string) =>
  s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

/** A menu item or button name as Weft shows it, with a real ellipsis. */
const label = (s: string) => escape(s.trim().replace(/\.\.\.$/, '…'));

function keys(text: string): string {
  // "+" joins keys when another key follows it, so :kbd[+] and :kbd[Cmd++] name the plus key.
  const caps = text.split(/\+(?=.)/).map((k) => `<kbd>${escape(k.trim())}</kbd>`);
  return `<kbd class="keys">${caps.join('<span class="keys__plus">+</span>')}</kbd>`;
}

function menu(text: string): string {
  // The chevron is a picture. Screen readers and copied text get the ">" it stands for.
  const sep = '<span class="menu__sep" aria-hidden="true"></span><span class="sr-only"> &gt; </span>';
  const items = text.split('>').map((item) => `<span class="menu__item">${label(item)}</span>`);
  return `<span class="ui menu">${items.join(sep)}</span>`;
}

const render: Record<string, (text: string) => string> = {
  kbd: keys,
  menu,
  ui: (text) => `<span class="ui">${label(text)}</span>`,
};

export function weftUi(): MdastPluginDefinition {
  return {
    name: 'weft-ui',
    textDirective(node, ctx) {
      const html = render[node.name];
      if (!html) return;
      return { type: 'html', value: html(ctx.textContent(node)) };
    },
    containerDirective(node) {
      if (node.name !== 'pair') return;
      // A paragraph that renders as a div, the way Starlight builds its asides.
      return {
        type: 'paragraph',
        data: { hName: 'div', hProperties: { class: 'code-pair' } },
        children: node.children,
      } as never;
    },
  };
}
