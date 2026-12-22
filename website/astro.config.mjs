import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const luGrammarPath = path.resolve(__dirname, '../editors/vscode/syntaxes/lu.tmLanguage.json');
const luGrammar = JSON.parse(fs.readFileSync(luGrammarPath, 'utf8'));
luGrammar.name = 'lu';
luGrammar.aliases = ['lu-lang'];

const site = process.env.SITE_URL || 'https://lu-lang-org.github.io';
const base = process.env.SITE_BASE ?? '/lu';

export default defineConfig({
  site,
  base,
  integrations: [
    starlight({
      title: 'Lu',
      description: 'Documentation for the Lu programming language — memory-safe systems, networking, and AI agents.',
      logo: {
        src: './src/assets/logo.svg',
      },
      favicon: '/favicon.svg',
      social: [
        { icon: 'github', label: 'GitHub', href: 'https://github.com/lu-lang-org/lu' },
      ],
      editLink: {
        baseUrl: 'https://github.com/lu-lang-org/lu/edit/main/website/',
      },
      customCss: ['./src/styles/custom.css'],
      expressiveCode: {
        shiki: {
          langs: [luGrammar],
        },
      },
      sidebar: [
        {
          label: 'Getting Started',
          items: [
            { label: 'Installation', slug: 'guides/installation' },
            { label: 'Quick Start', slug: 'guides/quickstart' },
            { label: 'CLI Reference', slug: 'guides/cli' },
          ],
        },
        {
          label: 'Language Specification',
          items: [
            { label: 'Full Specification (SPEC)', slug: 'reference/spec' },
          ],
        },
        {
          label: 'Standard Library (std/*)',
          autogenerate: { directory: 'std' },
        },
        {
          label: 'First-Party Packages',
          autogenerate: { directory: 'packages' },
        },
      ],
    }),
  ],
});
