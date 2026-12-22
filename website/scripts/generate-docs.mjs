#!/usr/bin/env node
// Generates Starlight documentation pages from docs/INSTALL.md, SPEC.md,
// and live `lu doc` output across all `std/*` and `packages/*` modules.

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const WEBSITE_DIR = path.resolve(__dirname, '..');
const REPO_ROOT = path.resolve(WEBSITE_DIR, '..');
const DOCS_DIR = path.join(WEBSITE_DIR, 'src', 'content', 'docs');

function ensureDir(dir) {
  fs.mkdirSync(dir, { recursive: true });
}

function stripLeadingH1(md) {
  return md.replace(/^#\s+[^\n]+\n+/, '');
}

function writeDoc(relPath, title, description, body) {
  const fullPath = path.join(DOCS_DIR, relPath);
  ensureDir(path.dirname(fullPath));
  const safeTitle = JSON.stringify(title);
  const safeDesc = JSON.stringify(description);
  const content = `---\ntitle: ${safeTitle}\ndescription: ${safeDesc}\n---\n\n${body.trim()}\n`;
  fs.writeFileSync(fullPath, content, 'utf8');
}

function ensureLuBinary() {
  if (process.env.LU_BIN && fs.existsSync(process.env.LU_BIN)) {
    return process.env.LU_BIN;
  }
  const tmpBin = path.join(os.tmpdir(), process.platform === 'win32' ? 'lu_docs.exe' : 'lu_docs');
  const seed = path.join(REPO_ROOT, 'bootstrap', 'lu.c');
  const stale = !fs.existsSync(tmpBin) || fs.statSync(seed).mtimeMs > fs.statSync(tmpBin).mtimeMs;
  if (stale) {
    const cc = process.env.CC || 'cc';
    console.log(`[docs] Compiling bootstrap/lu.c with ${cc}...`);
    execFileSync(cc, ['-std=gnu11', '-O1', '-pthread', '-w', seed, '-lm', '-o', tmpBin], {
      stdio: 'inherit',
    });
  }
  return tmpBin;
}

// 1. Copy logo assets from repo root.
const logoSrc = path.join(REPO_ROOT, 'assets', 'logo.svg');
if (fs.existsSync(logoSrc)) {
  ensureDir(path.join(WEBSITE_DIR, 'src', 'assets'));
  ensureDir(path.join(WEBSITE_DIR, 'public'));
  fs.copyFileSync(logoSrc, path.join(WEBSITE_DIR, 'src', 'assets', 'logo.svg'));
  fs.copyFileSync(logoSrc, path.join(WEBSITE_DIR, 'public', 'favicon.svg'));
}

// 2. Sync docs/INSTALL.md -> guides/installation.md
const installMd = fs.readFileSync(path.join(REPO_ROOT, 'docs', 'INSTALL.md'), 'utf8')
  .replace(/\]\(\.\.\/SPEC\.md\)/g, '](../reference/spec/)')
  .replace(/\]\(\.\.\/editors\/vscode\/\)/g, '](https://github.com/lu-lang-org/lu/tree/main/editors/vscode)')
  .replace(/\]\(\.\.\/examples\/\)/g, '](https://github.com/lu-lang-org/lu/tree/main/examples)');
writeDoc(
  'guides/installation.md',
  'Installation',
  'Install the Lu compiler and toolchain on macOS, Linux, and Windows.',
  stripLeadingH1(installMd),
);

// 3. Sync SPEC.md -> reference/spec.md
const specMd = fs.readFileSync(path.join(REPO_ROOT, 'SPEC.md'), 'utf8');
writeDoc(
  'reference/spec.md',
  'Language Specification',
  'Complete specification and milestone log for the Lu programming language.',
  stripLeadingH1(specMd),
);

// 4. Generate std/* API docs via `lu doc std/<name>`.
const luBin = ensureLuBinary();
const stdDir = path.join(REPO_ROOT, 'std');
const stdFiles = fs.readdirSync(stdDir).filter((f) => f.endsWith('.lu')).sort();
let stdCount = 0;
for (const file of stdFiles) {
  const modName = file.replace(/\.lu$/, '');
  const modPath = `std/${modName}`;
  try {
    const out = execFileSync(luBin, ['doc', modPath], { encoding: 'utf8' });
    writeDoc(
      `std/${modName}.md`,
      modPath,
      `Standard library reference for ${modPath}.`,
      stripLeadingH1(out),
    );
    stdCount += 1;
  } catch (err) {
    console.warn(`[docs] Skipping ${modPath}: ${err.message}`);
  }
}

// 5. Generate first-party packages/* API docs via `lu doc packages/<pkg>`.
const pkgsDir = path.join(REPO_ROOT, 'packages');
const pkgDirs = fs.readdirSync(pkgsDir).filter((d) => fs.statSync(path.join(pkgsDir, d)).isDirectory()).sort();
let pkgCount = 0;
for (const pkg of pkgDirs) {
  const pkgPath = path.join(pkgsDir, pkg);
  try {
    const out = execFileSync(luBin, ['doc', pkgPath], { encoding: 'utf8' });
    writeDoc(
      `packages/${pkg}.md`,
      `packages/${pkg}`,
      `API reference for the first-party Lu package ${pkg}.`,
      stripLeadingH1(out),
    );
    pkgCount += 1;
  } catch (err) {
    console.warn(`[docs] Skipping packages/${pkg}: ${err.message}`);
  }
}

console.log(`[docs] Generated ${stdCount} std/* modules and ${pkgCount} packages/* docs.`);
