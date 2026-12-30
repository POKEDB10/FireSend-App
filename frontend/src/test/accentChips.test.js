import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';

const SRC = join(dirname(fileURLToPath(import.meta.url)), '..');
const read = (rel) => readFileSync(join(SRC, rel), 'utf8');
const css = read('index.css');
const ruleBody = (selector) => css.split('\n' + selector + ' {')[1].split('}')[0];
const ACCENT = /--fs-accent|rgba\(254,\s*100,\s*11/;

it('settings group headings inherit the page text colour', () => {
  expect(css).toMatch(/\.fs-settings-page\s*\{[^}]*color:\s*var\(--fs-text\)/);
  for (const selector of ['.fs-settings-group', '.fs-settings-group h2']) {
    const body = ruleBody(selector);
    expect(body).not.toMatch(ACCENT);
    expect(body).not.toMatch(/\bcolor:/);
  }
});

it('profile rows use theme classes, tags are neutral; selection states keep the accent', () => {
  const src = read('components/ProfilePicker.jsx');
  const row = src.slice(src.indexOf('export const ProfileRow'), src.indexOf('// Profile count'));
  expect(row).not.toMatch(/style=\{\{|rgba\(|#[0-9a-f]{6}\b/i);
  const tag = ruleBody('.fs-profile-row__tags');
  expect(row).toContain(`<div className="fs-profile-row__tags">{tags.join(', ')}</div>`);
  expect(tag).not.toMatch(ACCENT);
  expect(tag).toMatch(/color:\s*var\(--fs-text-dim\)/);
  expect(css).toMatch(/\.fs-profile-row-active,\s*\.fs-profile-row--connected\s*\{[^}]*background:\s*var\(--fs-accent-soft\)/);
  expect(src).toContain('aria-pressed={selectedTag === null}');
  expect(src).toContain('aria-pressed={active}');
  expect(css).toMatch(/\.fs-tag-filter-bar \[aria-pressed="true"\]\s*\{[^}]*color:\s*var\(--fs-accent\)/);
});

it('the permissions modal heading and octal field are not accent', () => {
  const src = read('components/PermissionsModal.jsx');
  expect(src).toContain('<h3 className="fs-modal-title">Permissions and owner</h3>');
  const octal = src.match(/<Input variant="input"[^>]*value=\{octalText\}[\s\S]*?\/>/);
  expect(octal[0]).not.toMatch(ACCENT);
  for (const selector of ['.fs-modal-title', '.fs-input']) {
    const body = ruleBody(selector);
    expect(body).not.toMatch(ACCENT);
    expect(body).toMatch(/color:\s*var\(--fs-text\)/);
  }
});
