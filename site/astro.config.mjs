import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

export default defineConfig({
  site: 'https://forge18.github.io',
  base: '/farsite',
  integrations: [
    starlight({
      title: 'Farsite',
      description: 'Token-efficient automation tools for AI agents across web, games, and desktop apps.',
      favicon: '/favicon.svg',
      logo: {
        src: './src/assets/logo-mark-dark.svg',
        alt: 'Farsite',
      },
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/forge18/farsite' },
      ],
      head: [
        {
          tag: 'link',
          attrs: { rel: 'icon', href: '/farsite/favicon.ico', sizes: 'any' },
        },
        {
          tag: 'link',
          attrs: { rel: 'apple-touch-icon', href: '/farsite/apple-touch-icon.png' },
        },
        {
          tag: 'script',
          content: "document.documentElement.dataset.theme = 'dark'; localStorage.setItem('starlight-theme', 'dark');",
        },
      ],
      components: {
        ThemeSelect: './src/components/EmptyThemeSelect.astro',
      },
      customCss: [
        '@fontsource/space-grotesk/500.css',
        '@fontsource/space-grotesk/600.css',
        '@fontsource/space-grotesk/700.css',
        '@fontsource/ibm-plex-sans/400.css',
        '@fontsource/ibm-plex-sans/500.css',
        '@fontsource/ibm-plex-sans/600.css',
        '@fontsource/jetbrains-mono/400.css',
        '@fontsource/jetbrains-mono/500.css',
        '@fontsource/jetbrains-mono/600.css',
        '@fontsource/jetbrains-mono/700.css',
        './src/styles/starlight-dark.css',
      ],
      sidebar: [
        {
          label: 'Start Here',
          items: [
            { label: 'Overview', slug: 'docs' },
            { label: 'Install', slug: 'docs/install' },
            { label: 'Agent Integration', slug: 'docs/agent-integration' },
          ],
        },
        {
          label: 'farsite-web',
          badge: { text: 'v0.9.0', variant: 'tip' },
          items: [
            { label: 'Quickstart', slug: 'docs/web/quickstart' },
            { label: 'Engines & Attach', slug: 'docs/web/engines-and-attach' },
            { label: 'Workflows', slug: 'docs/web/workflows' },
            { label: 'Guardrails & Vault', slug: 'docs/web/guardrails-and-vault' },
            { label: 'Debugging & Audits', slug: 'docs/web/debugging-and-audits' },
            { label: 'Configuration', slug: 'docs/web/configuration' },
            { label: 'CLI Reference', slug: 'docs/web/cli-reference' },
          ],
        },
        {
          label: 'farsite-game',
          badge: { text: 'Alpha', variant: 'note' },
          items: [
            { label: 'Overview', slug: 'docs/game/overview' },
            { label: 'Engines & Dev SDKs', slug: 'docs/game/engines-and-sdks' },
            { label: 'Workflows', slug: 'docs/game/workflows' },
            { label: 'CLI Reference', slug: 'docs/game/cli-reference' },
          ],
        },
        {
          label: 'farsite-app',
          badge: { text: 'Roadmap', variant: 'caution' },
          items: [
            { label: 'Roadmap', slug: 'docs/app/roadmap' },
          ],
        },
        {
          label: 'Reference',
          items: [
            { label: 'Benchmarks', slug: 'docs/benchmarks' },
            { label: 'Security & Stability', slug: 'docs/security-and-stability' },
          ],
        },
      ],
    }),
  ],
});
