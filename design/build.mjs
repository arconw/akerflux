// Compiles design/src into a static site in design/dist.
// Pages: src/pages/**/*.html, first line `<!-- @title: ... -->`.
// Sections: `<!-- @include partials/x.html -->` (paths relative to src/).
// Styles: src/styles/main.scss. Scripts: SCRIPTS below, concatenated in order.
import { readFile, writeFile, readdir, mkdir, rm } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as sass from 'sass';

const here = path.dirname(fileURLToPath(import.meta.url));
const srcDir = path.join(here, 'src');
const distDir = path.join(here, 'dist');
const INCLUDE = /<!--\s*@include\s+(\S+?)\s*-->/g;
const TITLE = /^<!--\s*@title:\s*(.+?)\s*-->\r?\n?/;
const NAV_ORDER = ['index.html', 'colors.html', 'typography.html', 'components.html', 'app.html', 'settings.html', 'dialogs.html'];
const SCRIPTS = ['core.js', 'app.js', 'settings.js', 'issues.js'];

async function expand(rel, chain = []) {
  if (chain.includes(rel)) throw new Error(`include cycle: ${[...chain, rel].join(' -> ')}`);
  const text = await readFile(path.join(srcDir, rel), 'utf8');
  let out = '';
  let last = 0;
  for (const match of text.matchAll(INCLUDE)) {
    out += text.slice(last, match.index) + (await expand(match[1], [...chain, rel]));
    last = match.index + match[0].length;
  }
  return out + text.slice(last);
}

async function listHtml(dir) {
  const entries = await readdir(path.join(srcDir, dir), { withFileTypes: true });
  const files = [];
  for (const entry of entries) {
    const rel = path.posix.join(dir, entry.name);
    if (entry.isDirectory()) files.push(...(await listHtml(rel)));
    else if (entry.name.endsWith('.html')) files.push(rel);
  }
  return files.sort();
}

await rm(distDir, { recursive: true, force: true });

const pages = [];
for (const file of await listHtml('pages')) {
  const raw = await readFile(path.join(srcDir, file), 'utf8');
  const title = raw.match(TITLE)?.[1];
  if (!title) throw new Error(`${file}: missing first-line @title directive`);
  pages.push({ file, out: path.posix.relative('pages', file), title });
}
const rank = (p) => { const i = NAV_ORDER.indexOf(p.out); return i === -1 ? NAV_ORDER.length : i; };
pages.sort((a, b) => rank(a) - rank(b) || a.out.localeCompare(b.out, undefined, { numeric: true }));

function nav(current, base) {
  const link = (p) => `<a href="${base}${p.out}"${p.out === current ? ' class="is-active" aria-current="page"' : ''}>${p.title}</a>`;
  const top = pages.filter((p) => !p.out.includes('/')).map(link).join('');
  const issues = pages.filter((p) => p.out.startsWith('issues/')).map(link).join('');
  return `<div class="design-nav__group">${top}</div>` +
    (issues ? `<div class="design-nav__group"><span class="design-nav__label">Issues</span>${issues}</div>` : '');
}

// Icons come from ui/icons so the design uses the same SVGs as the app.
const iconDir = path.join(here, '..', 'ui', 'icons');
async function inlineIcons(html) {
  const names = [...new Set([...html.matchAll(/\{\{icon:([a-z-]+)\}\}/g)].map((m) => m[1]))];
  const icons = Object.fromEntries(await Promise.all(names.map(async (name) => {
    const svg = await readFile(path.join(iconDir, `${name}.svg`), 'utf8');
    return [name, svg.trim().replaceAll('#fff', 'currentColor').replace('<svg ', '<svg aria-hidden="true" ')];
  })));
  return html
    .replace(/\{\{icon:([a-z-]+)\}\}/g, (_, name) => {
      if (!icons[name]) throw new Error(`missing icon: ${name}`);
      return icons[name];
    })
    .replace(/\{\{cells:(\d+)\}\}/g, (_, n) => '<i class="lv0"></i>'.repeat(Number(n)));
}

const layout = await readFile(path.join(srcDir, 'layout.html'), 'utf8');
for (const page of pages) {
  const base = '../'.repeat(page.out.split('/').length - 1);
  const body = await inlineIcons((await expand(page.file)).replace(TITLE, ''));
  const html = layout
    .replaceAll('{{title}}', page.title)
    .replaceAll('{{nav}}', nav(page.out, base))
    .replaceAll('{{content}}', body)
    .replaceAll('{{base}}', base);
  await mkdir(path.dirname(path.join(distDir, page.out)), { recursive: true });
  await writeFile(path.join(distDir, page.out), html);
}

const css = sass.compile(path.join(srcDir, 'styles', 'main.scss'), { style: 'expanded' }).css;
const js = (await Promise.all(SCRIPTS.map((f) => readFile(path.join(srcDir, 'scripts', f), 'utf8')))).join('\n;\n');
await mkdir(path.join(distDir, 'assets'), { recursive: true });
await writeFile(path.join(distDir, 'assets', 'app.css'), css);
await writeFile(path.join(distDir, 'assets', 'app.js'), js);
console.log(`built ${pages.length} pages, css ${css.length} B, js ${js.length} B -> design/dist/`);
