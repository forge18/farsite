import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const docsDir = path.join(root, 'src', 'content', 'docs', 'docs');
const publicDir = path.join(root, 'public');
const siteBase = 'https://forge18.github.io/farsite';

const orderedPages = [
  'index.mdx',
  'benchmarks.mdx',
  'architecture-and-security.mdx',
  'web/installation.mdx',
  'web/quickstart.mdx',
  'web/agent-setup.mdx',
  'web/concepts/region-maps-and-refs.mdx',
  'web/concepts/causal-diffs.mdx',
  'web/concepts/sessions-and-daemon.mdx',
  'web/guides/browsers-and-attach.mdx',
  'web/guides/locating-and-acting.mdx',
  'web/guides/waiting-and-assertions.mdx',
  'web/guides/batch-stdio-and-recipes.mdx',
  'web/guides/guardrails-and-vault.mdx',
  'web/guides/network-and-mocking.mdx',
  'web/guides/visuals-a11y-and-traces.mdx',
  'web/guides/troubleshooting.mdx',
  'web/reference/cli-commands.mdx',
  'web/reference/configuration.mdx',
  'game/installation.mdx',
  'game/quickstart.mdx',
  'game/concepts/worldmap-and-refs.mdx',
  'game/concepts/zero-injection.mdx',
  'game/engines/bevy.mdx',
  'game/engines/cocos2dx.mdx',
  'game/engines/defold.mdx',
  'game/engines/fna.mdx',
  'game/engines/gamemaker.mdx',
  'game/engines/gdevelop.mdx',
  'game/engines/godot.mdx',
  'game/engines/libgdx.mdx',
  'game/engines/love.mdx',
  'game/engines/monogame.mdx',
  'game/engines/phaser.mdx',
  'game/engines/pygame.mdx',
  'game/engines/raylib.mdx',
  'game/engines/renpy.mdx',
  'game/engines/rpgmaker.mdx',
  'game/engines/sdl3.mdx',
  'game/engines/sfml.mdx',
  'game/engines/unity.mdx',
  'game/engines/unreal.mdx',
  'game/guides/sdk.mdx',
  'game/guides/input-and-clock.mdx',
  'game/guides/audits-and-assertions.mdx',
  'game/guides/buffers-and-traces.mdx',
  'game/guides/troubleshooting.mdx',
  'game/reference/cli-commands.mdx',
  'app/roadmap.mdx',
];

function parseFrontmatter(raw) {
  const m = raw.match(/^---\n([\s\S]*?)\n---\n([\s\S]*)$/);
  if (!m) return { title: '', description: '', body: raw.trim() };
  const fm = {};
  for (const line of m[1].split('\n')) {
    const kv = line.match(/^([a-zA-Z0-9_-]+):\s*(.*)$/);
    if (kv) fm[kv[1]] = kv[2].replace(/^['"]|['"]$/g, '').trim();
  }
  return { title: fm.title || '', description: fm.description || '', body: m[2].trim() };
}

function pageUrl(rel) {
  if (rel === 'index.mdx') return `${siteBase}/docs/`;
  return `${siteBase}/docs/${rel.replace(/\.mdx?$/, '')}/`;
}

const indexLines = [
  '# Farsite',
  '',
  '> Token-efficient Rust CLI tools that let AI agents interact with and verify real software across web (`farsite-web`), game development (`farsite-game`), and native desktop apps (`farsite-app`) — returning only what matters.',
  '',
  `Full bundled documentation: ${siteBase}/llms-full.txt`,
  '',
  '## Documentation',
  '',
];

const fullSections = [
  '# Farsite — Complete Documentation',
  '',
  `Source: ${siteBase}/docs/`,
  '',
];

function cleanForLlms(md) {
  return md
    .replace(/^import\s+.*?;?\s*$/gm, '')
    .replace(/<Diagram\s+[^>]*caption="([^"]+)"[^>]*\/>/g, '_Diagram: $1_')
    .replace(/<Diagram\s+[^>]*\/>/g, '')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
}

for (const rel of orderedPages) {
  const raw = fs.readFileSync(path.join(docsDir, rel), 'utf8');
  const { title, description, body } = parseFrontmatter(raw);
  const url = pageUrl(rel);
  const sectionTag = rel.startsWith('web/')
    ? 'Web CLI: '
    : rel.startsWith('game/')
      ? 'Game CLI: '
      : rel.startsWith('app/')
        ? 'App CLI: '
        : '';
  indexLines.push(`- [${sectionTag}${title}](${url}): ${description}`);
  fullSections.push(`---\n\n# ${sectionTag}${title}\n\nURL: ${url}\n\n${cleanForLlms(body)}\n`);
}

fs.writeFileSync(path.join(publicDir, 'llms.txt'), indexLines.join('\n') + '\n', 'utf8');
fs.writeFileSync(path.join(publicDir, 'llms-full.txt'), fullSections.join('\n'), 'utf8');
console.log(`Generated public/llms.txt and public/llms-full.txt (${orderedPages.length} pages)`);
