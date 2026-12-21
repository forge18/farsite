import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const docsDir = path.join(root, 'src', 'content', 'docs', 'docs');
const publicDir = path.join(root, 'public');
const siteBase = 'https://forge18.github.io/farsite';

const orderedPages = [
  'index.mdx',
  'install.mdx',
  'agent-integration.mdx',
  'web/quickstart.mdx',
  'web/engines-and-attach.mdx',
  'web/workflows.mdx',
  'web/guardrails-and-vault.mdx',
  'web/debugging-and-audits.mdx',
  'web/configuration.mdx',
  'web/cli-reference.mdx',
  'game/overview.mdx',
  'game/engines-and-sdks.mdx',
  'game/workflows.mdx',
  'game/cli-reference.mdx',
  'app/roadmap.mdx',
  'benchmarks.mdx',
  'security-and-stability.mdx',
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

for (const rel of orderedPages) {
  const raw = fs.readFileSync(path.join(docsDir, rel), 'utf8');
  const { title, description, body } = parseFrontmatter(raw);
  const url = pageUrl(rel);
  const sectionTag = rel.startsWith('web/')
    ? 'farsite-web: '
    : rel.startsWith('game/')
      ? 'farsite-game: '
      : rel.startsWith('app/')
        ? 'farsite-app: '
        : '';
  indexLines.push(`- [${sectionTag}${title}](${url}): ${description}`);
  fullSections.push(`---\n\n# ${sectionTag}${title}\n\nURL: ${url}\n\n${body}\n`);
}

fs.writeFileSync(path.join(publicDir, 'llms.txt'), indexLines.join('\n') + '\n', 'utf8');
fs.writeFileSync(path.join(publicDir, 'llms-full.txt'), fullSections.join('\n'), 'utf8');
console.log(`Generated public/llms.txt and public/llms-full.txt (${orderedPages.length} pages)`);
