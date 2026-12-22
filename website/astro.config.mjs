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

const ebnfGrammar = {
  name: 'ebnf',
  scopeName: 'source.ebnf',
  patterns: [
    { name: 'comment.block.ebnf', begin: '/\\*', end: '\\*/' },
    { name: 'string.quoted.double.ebnf', begin: '"', end: '"' },
    { name: 'string.quoted.single.ebnf', begin: "'", end: "'" },
    { name: 'entity.name.type.ebnf', match: '\\b[a-z_][a-z0-9_]*\\b' },
    { name: 'entity.name.class.ebnf', match: '\\b[A-Z][A-Za-z0-9_]*\\b' },
    { name: 'keyword.operator.ebnf', match: '[=|().\\[\\]{}…]' },
  ],
};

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
      tableOfContents: { minHeadingLevel: 2, maxHeadingLevel: 3 },
      expressiveCode: {
        shiki: {
          langs: [luGrammar, ebnfGrammar],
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
            { label: 'Overview & Full Spec', slug: 'reference/spec' },
            { label: 'Notation & EBNF', link: '/reference/spec/#notation' },
            { label: 'Characters', link: '/reference/spec/#characters' },
            { label: 'Comments & Tokens', link: '/reference/spec/#tokens' },
            { label: 'Identifiers & Keywords', link: '/reference/spec/#identifiers' },
            { label: 'Literals', link: '/reference/spec/#integer-literals' },
            { label: 'Types', link: '/reference/spec/#4-types' },
            { label: 'Operators & Control Flow', link: '/reference/spec/#operators' },
            { label: 'Ownership & Borrowing', link: '/reference/spec/#6-ownership-and-borrowing' },
            { label: 'Generics & Interfaces', link: '/reference/spec/#7-structs-methods-enums-interfaces-generics' },
            { label: 'Errors & Panics', link: '/reference/spec/#8-errors' },
            { label: 'Concurrency', link: '/reference/spec/#9-concurrency' },
            { label: 'Agents & Capabilities', link: '/reference/spec/#10-agents' },
            { label: 'Modules & Visibility', link: '/reference/spec/#11-modules-and-visibility' },
            { label: 'Unsafe & FFI', link: '/reference/spec/#12-unsafe-and-ffi' },
            { label: 'Tooling', link: '/reference/spec/#13-tooling' },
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
