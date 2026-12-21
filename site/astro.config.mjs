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
      expressiveCode: {
        themes: ['github-dark-default'],
        styleOverrides: {
          borderRadius: '10px',
          borderColor: '#1E2A3B',
          codeBackground: '#0B1220',
          frames: {
            frameBoxShadowCssValue: 'none',
            terminalBackground: '#0B1220',
            terminalTitlebarBackground: '#080D17',
            terminalTitlebarBorderBottomColor: '#1B2638',
            editorTabBarBackground: '#080D17',
            editorTabBarBorderBottomColor: '#1B2638',
            editorActiveTabBackground: '#0B1220',
          },
        },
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
        Header: './src/components/DocsHeader.astro',
        Sidebar: './src/components/ProductSidebar.astro',
        PageTitle: './src/components/DocsPageTitle.astro',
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
          label: 'Overview',
          items: [
            { label: 'Introduction', slug: 'docs' },
            { label: 'Benchmarks', slug: 'docs/benchmarks' },
            { label: 'Architecture & Security', slug: 'docs/architecture-and-security' },
          ],
        },
      ],
    }),
  ],
});
