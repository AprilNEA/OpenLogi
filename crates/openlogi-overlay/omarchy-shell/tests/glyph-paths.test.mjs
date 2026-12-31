import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { parseGlyph } from '../GlyphPaths.mjs';

const catalogue = new URL('../../../openlogi-core/src/binding/action_ring/icon.rs', import.meta.url);
const assets = new URL('../../../openlogi-ui/action-icons/', import.meta.url);

test('the ring catalogue and cancel icon can be drawn as vector paths', () => {
  const filenames = [...readFileSync(catalogue, 'utf8').matchAll(/action-icons\/([^"]+\.svg)"/g)]
    .map(match => match[1]);
  assert.ok(filenames.length > 0);
  for (const name of new Set([...filenames, 'x.svg'])) {
    const paths = parseGlyph(readFileSync(new URL(name, assets), 'utf8'));
    assert.ok(paths?.stroke || paths?.fill, name);
  }
});

test('solid and outlined shapes keep their paint and relative origins', () => {
  const read = name => parseGlyph(readFileSync(new URL(name, assets), 'utf8'));
  const palette = read('palette.svg');
  assert.match(palette.fill, /a0\.5 0\.5 /);
  assert.ok(palette.stroke);
  assert.match(read('x.svg').stroke, /M0 0 m6 6/);
  assert.deepEqual(read('bolt.svg').viewBox, [7, 7, 32, 32]);
  assert.ok(read('bolt.svg').oddEven);
});

test('SVG features outside the ring glyph subset fall back to the SVG image renderer', () => {
  assert.equal(parseGlyph('<svg viewBox="0 0 24 24"><path d="M1 1" transform="translate(2)"/></svg>'), null);
  assert.equal(parseGlyph('<svg viewBox="0 0 24 24"><image href="file:///image.png"/></svg>'), null);
  assert.equal(parseGlyph('<svg viewBox="0 0 24 24" fill="none"><line x1="6" y1="12" x2="18" y2="12" stroke="currentColor"/></svg>'), null);
  const square = '<path d="M4 4H16V16H4Z" fill-rule="evenodd"/>';
  const overlapping = '<path d="M8 8H20V20H8Z" fill-rule="evenodd"/>';
  assert.equal(parseGlyph('<svg viewBox="0 0 24 24">' + square + overlapping + '</svg>'), null);
  const clockwise = '<path d="M4 4H16V16H4Z"/>';
  const counterclockwise = '<path d="M8 8V20H20V8Z"/>';
  assert.equal(parseGlyph('<svg viewBox="0 0 24 24">' + clockwise + counterclockwise + '</svg>'), null);
});
