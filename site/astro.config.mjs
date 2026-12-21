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
          label: 'Getting Started',
          items: [
            { label: 'Overview', slug: 'docs' },
          ],
        },
      ],
    }),
  ],
});
