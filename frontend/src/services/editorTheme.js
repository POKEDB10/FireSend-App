import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { EditorView } from '@codemirror/view';
import { tags } from '@lezer/highlight';

// The editor in the colours of the app theme. The values are CSS variables, so a theme change needs no work here;
// --fs-code-* are in index.css.
const code = (name) => `var(--fs-code-${name})`;
const mix = (color, percent, over = 'transparent') => `color-mix(in srgb, ${color} ${percent}%, ${over})`;
const TEXT = 'var(--fs-text)';
const ACCENT = 'var(--fs-accent)';
const FOCUSED_SELECTION = '&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground';

const look = EditorView.theme({
  '&': { height: '100%', color: TEXT, backgroundColor: 'var(--fs-editor-bg)' },
  '&.cm-focused': { outline: 'none' },
  '.cm-scroller': { overflow: 'auto', fontFamily: 'var(--fs-font-mono)', lineHeight: '1.5' },
  '.cm-content': { padding: '4px 0', caretColor: TEXT },
  '.cm-line': { padding: '0 8px' },
  '.cm-cursor, .cm-dropCursor': { borderLeftColor: TEXT, borderLeftWidth: '2px' },
  [`.cm-selectionBackground, ${FOCUSED_SELECTION}`]: { backgroundColor: mix(ACCENT, 32) },
  '.cm-activeLine': { backgroundColor: mix(TEXT, 5) },
  '.cm-gutters': { backgroundColor: 'transparent', color: 'var(--fs-text-dim)', borderRight: '1px solid var(--fs-border-soft)' },
  '.cm-activeLineGutter': { backgroundColor: mix(TEXT, 5), color: TEXT },
  '.cm-foldGutter .cm-gutterElement': { cursor: 'pointer', padding: '0 2px' },
  '&.cm-focused .cm-matchingBracket': { backgroundColor: mix(TEXT, 14), outline: `1px solid ${mix(TEXT, 40)}` },
  '&.cm-focused .cm-nonmatchingBracket': { backgroundColor: mix('var(--fs-danger)', 20) },
  '.cm-searchMatch': { backgroundColor: mix('var(--fs-warning)', 30) },
  '.cm-searchMatch.cm-searchMatch-selected': { backgroundColor: mix('var(--fs-warning)', 60) },
  '.cm-selectionMatch': { backgroundColor: mix(ACCENT, 18) },
  '.cm-tooltip': { backgroundColor: 'var(--fs-surface-1)', border: '1px solid var(--fs-border)', borderRadius: 'var(--fs-radius-6)', boxShadow: 'var(--fs-shadow-pop)', color: TEXT },
  '.cm-tooltip-autocomplete ul li': { padding: '4px 8px', cursor: 'pointer' },
  '.cm-tooltip.cm-tooltip-autocomplete > ul > li[aria-selected]': { backgroundColor: 'var(--fs-accent-soft)', color: TEXT },
  '.cm-specialChar': { color: 'var(--fs-danger)' },
  '.cm-foldPlaceholder': { background: 'var(--fs-surface-3)', border: 0, color: TEXT, padding: '0 4px', margin: '0 2px', cursor: 'pointer' },
});

const highlight = HighlightStyle.define([
  { tag: [tags.keyword, tags.tagName, tags.heading, tags.annotation], color: code('keyword') },
  { tag: [tags.variableName, tags.propertyName, tags.attributeName, tags.typeName, tags.className, tags.namespace, tags.link], color: code('name') },
  { tag: [tags.string, tags.regexp, tags.escape, tags.attributeValue], color: code('string') },
  { tag: [tags.number, tags.bool, tags.null], color: code('number') },
  { tag: [tags.comment, tags.docString, tags.meta], color: code('comment') },
  { tag: [tags.heading, tags.strong], fontWeight: '600' },
  { tag: tags.emphasis, fontStyle: 'italic' },
  { tag: tags.strikethrough, textDecoration: 'line-through' },
  { tag: tags.link, textDecoration: 'underline' },
  { tag: tags.invalid, textDecoration: 'underline wavy var(--fs-danger)' },
]);

export const editorTheme = [look, syntaxHighlighting(highlight)];
