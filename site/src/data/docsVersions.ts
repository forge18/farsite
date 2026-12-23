export type VersionProductKey = 'overview' | 'web' | 'game' | 'app';

export interface DocVersion {
  /** Machine identifier used in URL prefixes for archived versions (e.g. "v0.9"). */
  id: string;
  /** Label shown in the version selector button and menu. */
  label: string;
  /** Short badge shown beside the version in the dropdown menu. */
  status: 'Current' | 'Pre-release' | 'Planned' | 'Archived';
  /** Short description shown beneath the version in the dropdown menu. */
  summary: string;
  /** Empty string for the current release (canonical `/farsite/docs/<product>/...`); `<id>` for archived snapshots (`/farsite/docs/<product>/<id>/...`). */
  slugPrefix: string;
  /** True for the default unprefixed release of this product. */
  current: boolean;
}

/**
 * Per-product documentation versions.
 *
 * Pinned to each product's current release until manually bumped:
 * - Web CLI:  v0.9
 * - Game CLI: v0.2 Beta
 * - App CLI:  Roadmap
 * - Overview: unversioned (no selector shown)
 *
 * To snapshot a product release later (for example Web CLI v0.9 -> v1.0):
 * 1. Copy `site/src/content/docs/docs/web/` into `site/src/content/docs/docs/web/v0.9/`
 * 2. Mark `v0.9` under `web` with `status: 'Archived'`, `slugPrefix: 'v0.9'`, `current: false`
 * 3. Add `v1.0` at the top of `web` with `slugPrefix: ''`, `current: true`
 */
export const PRODUCT_VERSIONS: Record<VersionProductKey, DocVersion[]> = {
  overview: [],
  web: [
    {
      id: 'v0.9',
      label: 'v0.9',
      status: 'Current',
      summary: 'Web CLI (farsite-web)',
      slugPrefix: '',
      current: true,
    },
  ],
  game: [
    {
      id: 'v0.2-beta',
      label: 'v0.2 Beta',
      status: 'Pre-release',
      summary: 'Game CLI (farsite-game)',
      slugPrefix: '',
      current: true,
    },
  ],
  app: [
    {
      id: 'roadmap',
      label: 'Roadmap',
      status: 'Planned',
      summary: 'App CLI (farsite-app)',
      slugPrefix: '',
      current: true,
    },
  ],
};

/** Normalize a pathname into a clean relative slug without base prefix or leading/trailing slashes. */
export function normalizeDocsPath(pathname: string): string {
  return pathname.replace(/^\/farsite\/?/, '').replace(/^\/+|\/+$/g, '');
}

/** Detect the product key directly from a pathname. */
export function detectProductKey(pathname: string): VersionProductKey {
  const clean = normalizeDocsPath(pathname);
  if (clean.startsWith('docs/web')) return 'web';
  if (clean.startsWith('docs/game')) return 'game';
  if (clean.startsWith('docs/app')) return 'app';
  return 'overview';
}

export function getProductVersions(productKey: VersionProductKey): DocVersion[] {
  return PRODUCT_VERSIONS[productKey] ?? [];
}

export function getCurrentVersion(productKey: VersionProductKey): DocVersion | undefined {
  const list = getProductVersions(productKey);
  return list.find((v) => v.current) ?? list[0];
}

/** Detect which DocVersion a URL belongs to for its active product. */
export function detectVersion(pathname: string): DocVersion | undefined {
  const clean = normalizeDocsPath(pathname);
  const productKey = detectProductKey(pathname);
  const list = getProductVersions(productKey);
  if (list.length === 0) return undefined;

  for (const v of list) {
    if (!v.slugPrefix) continue;
    const prefix = `docs/${productKey}/${v.slugPrefix}`;
    if (clean === prefix || clean.startsWith(`${prefix}/`)) {
      return v;
    }
  }
  return getCurrentVersion(productKey);
}

/**
 * Strip an archived per-product version segment (`docs/web/v0.9/quickstart` -> `docs/web/quickstart`)
 * so sidebar highlighting and breadcrumbs work identically across versions.
 */
export function stripVersionFromPath(pathname: string): string {
  const clean = normalizeDocsPath(pathname);
  const productKey = detectProductKey(pathname);
  const version = detectVersion(pathname);
  if (!version || !version.slugPrefix) return clean;
  const prefix = `docs/${productKey}/${version.slugPrefix}`;
  if (clean === prefix) return `docs/${productKey}`;
  if (clean.startsWith(`${prefix}/`)) {
    return `docs/${productKey}/${clean.slice(prefix.length + 1)}`;
  }
  return clean;
}

/** Build a versioned href for any canonical slug (`docs` or `docs/<product>/...`). */
export function versionedHref(
  slug: string,
  version?: DocVersion,
  base = '/farsite/',
): string {
  const normalizedBase = base.endsWith('/') ? base : `${base}/`;
  const cleanSlug = slug.replace(/^\/+|\/+$/g, '');
  if (!version || !version.slugPrefix) {
    return `${normalizedBase}${cleanSlug}/`;
  }
  const m = cleanSlug.match(/^docs\/(web|game|app)(?:\/(.*))?$/);
  if (!m) {
    return `${normalizedBase}${cleanSlug}/`;
  }
  const [, prod, rest] = m;
  return rest
    ? `${normalizedBase}docs/${prod}/${version.slugPrefix}/${rest}/`
    : `${normalizedBase}docs/${prod}/${version.slugPrefix}/`;
}

/** Build the target URL when switching from the current page to another DocVersion of the same product. */
export function switchVersionHref(
  currentPathname: string,
  targetVersion: DocVersion,
  base = '/farsite/',
): string {
  const canonicalSlug = stripVersionFromPath(currentPathname) || 'docs';
  return versionedHref(canonicalSlug, targetVersion, base);
}
