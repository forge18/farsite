import {
  stripVersionFromPath,
  versionedHref,
  getCurrentVersion,
  type DocVersion,
} from './docsVersions';

export type ProductKey = 'overview' | 'web' | 'game' | 'app';

export interface SidebarLink {
  label: string;
  slug: string;
}

export interface SidebarGroup {
  label: string;
  items: SidebarLink[];
}

export interface ProductNav {
  key: ProductKey;
  label: string;
  href: string;
  badge?: string;
  groups: SidebarGroup[];
}

export const PRODUCTS: ProductNav[] = [
  {
    key: 'overview',
    label: 'Overview',
    href: '/farsite/docs/',
    groups: [
      {
        label: 'Overview',
        items: [
          { label: 'Introduction', slug: 'docs' },
          { label: 'Benchmarks', slug: 'docs/benchmarks' },
          { label: 'Architecture & Security', slug: 'docs/architecture-and-security' },
        ],
      },
    ],
  },
  {
    key: 'web',
    label: 'Web CLI',
    href: '/farsite/docs/web/installation/',
    groups: [
      {
        label: 'Getting Started',
        items: [
          { label: 'Installation', slug: 'docs/web/installation' },
          { label: 'Quickstart', slug: 'docs/web/quickstart' },
          { label: 'Agent Setup', slug: 'docs/web/agent-setup' },
        ],
      },
      {
        label: 'Core Concepts',
        items: [
          { label: 'Region Maps & Refs', slug: 'docs/web/concepts/region-maps-and-refs' },
          { label: 'Causal Action Diffs', slug: 'docs/web/concepts/causal-diffs' },
          { label: 'Sessions & Daemon', slug: 'docs/web/concepts/sessions-and-daemon' },
        ],
      },
      {
        label: 'Guides',
        items: [
          { label: 'Browsers & CDP Attach', slug: 'docs/web/guides/browsers-and-attach' },
          { label: 'Locating & Acting', slug: 'docs/web/guides/locating-and-acting' },
          { label: 'Waiting & Assertions', slug: 'docs/web/guides/waiting-and-assertions' },
          { label: 'Batch, Stdio & Recipes', slug: 'docs/web/guides/batch-stdio-and-recipes' },
          { label: 'Guardrails & Secret Vault', slug: 'docs/web/guides/guardrails-and-vault' },
          { label: 'Network, HAR & Cassettes', slug: 'docs/web/guides/network-and-mocking' },
          { label: 'Visuals, A11y & Traces', slug: 'docs/web/guides/visuals-a11y-and-traces' },
          { label: 'Troubleshooting', slug: 'docs/web/guides/troubleshooting' },
        ],
      },
      {
        label: 'Reference',
        items: [
          { label: 'CLI Commands', slug: 'docs/web/reference/cli-commands' },
          { label: 'Configuration', slug: 'docs/web/reference/configuration' },
        ],
      },
    ],
  },
  {
    key: 'game',
    label: 'Game CLI',
    href: '/farsite/docs/game/installation/',
    groups: [
      {
        label: 'Getting Started',
        items: [
          { label: 'Installation & Host Setup', slug: 'docs/game/installation' },
          { label: 'Quickstart', slug: 'docs/game/quickstart' },
        ],
      },
      {
        label: 'Core Concepts',
        items: [
          { label: 'WorldMap & Refs', slug: 'docs/game/concepts/worldmap-and-refs' },
          { label: 'Zero-Injection Architecture', slug: 'docs/game/concepts/zero-injection' },
        ],
      },
      {
        label: 'Engines & Frameworks',
        items: [
          { label: 'Defold', slug: 'docs/game/engines/defold' },
          { label: 'Godot 4', slug: 'docs/game/engines/godot' },
          { label: 'Unity', slug: 'docs/game/engines/unity' },
          { label: 'Unreal Engine 5', slug: 'docs/game/engines/unreal' },
          { label: 'GameMaker', slug: 'docs/game/engines/gamemaker' },
          { label: 'RPG Maker & GDevelop', slug: 'docs/game/engines/web-engines' },
          { label: 'Code-Only Frameworks (12)', slug: 'docs/game/engines/frameworks' },
        ],
      },
      {
        label: 'Guides',
        items: [
          { label: 'Dev SDK Guide', slug: 'docs/game/guides/sdk' },
          { label: 'Input & Simulation Clock', slug: 'docs/game/guides/input-and-clock' },
          { label: 'Perf, Audio & Visual Audits', slug: 'docs/game/guides/audits-and-assertions' },
          { label: 'Render Buffers & Traces', slug: 'docs/game/guides/buffers-and-traces' },
          { label: 'Troubleshooting', slug: 'docs/game/guides/troubleshooting' },
        ],
      },
      {
        label: 'Reference',
        items: [
          { label: 'CLI Commands', slug: 'docs/game/reference/cli-commands' },
        ],
      },
    ],
  },
  {
    key: 'app',
    label: 'App CLI',
    href: '/farsite/docs/app/roadmap/',
    groups: [
      {
        label: 'App CLI',
        items: [
          { label: 'Roadmap', slug: 'docs/app/roadmap' },
        ],
      },
    ],
  },
];

export function productHref(product: ProductNav, version?: DocVersion, base = '/farsite/'): string {
  const firstSlug = product.groups[0]?.items[0]?.slug ?? 'docs';
  const effectiveVersion = version ?? getCurrentVersion(product.key);
  return versionedHref(firstSlug, effectiveVersion, base);
}

export function detectProduct(pathname: string): ProductNav {
  const clean = stripVersionFromPath(pathname);
  if (clean.startsWith('docs/web')) return PRODUCTS[1];
  if (clean.startsWith('docs/game')) return PRODUCTS[2];
  if (clean.startsWith('docs/app')) return PRODUCTS[3];
  return PRODUCTS[0];
}

export function findGroupLabel(pathname: string): { product: ProductNav; group: string } {
  const product = detectProduct(pathname);
  const clean = stripVersionFromPath(pathname);
  for (const g of product.groups) {
    if (g.items.some((i) => i.slug === clean)) {
      return { product, group: g.label };
    }
  }
  return { product, group: product.label };
}
