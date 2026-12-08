import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { idle, Phase, prepare, transition } from '../Session.mjs';

function offer(cursor = { x: 2, y: 398 }, size = 400) {
  const screen = { width: size, height: size };
  return prepare({
    cursor, diameter: 400, radius: 96, selected_slot_size: 62, dead_zone: 16,
    slots: Array.from({ length: 8 }, (_, index) => ({ index })),
  }, screen, { x: 0, y: 0 }, {});
}

function apply(state, type, view, x, y) {
  return transition(state, { type, view, x, y });
}

function visible(view) {
  const { state } = apply(idle, 'offer', view);
  return apply(state, 'mapped', view).state;
}

test('idle and mapping refuse input and out-of-order window callbacks', () => {
  const view = offer();
  for (const event of ['mapped', 'move', 'click', 'hidden', 'leave']) {
    assert.equal(apply(idle, event, view, 270, 200), null, event);
  }
  const { state } = apply(idle, 'offer', view);
  assert.equal(state.phase, Phase.Mapping);
  assert.equal(apply(state, 'hidden', view), null);
  assert.equal(apply(state, 'click', view, 270, 200), null);
  assert.equal(apply(state, 'mapped', view).reply, 'r');
  for (const event of ['disconnect', 'cancel']) {
    const closed = apply(state, event, view);
    assert.deepEqual(closed, { state: idle });
    assert.equal(apply(closed.state, 'mapped', view), null);
  }
});

test('hiding refuses input and sends one terminal event after unmapping', () => {
  const view = offer();
  const { state } = apply(visible(view), 'click', view, 270, 200);
  assert.equal(state.phase, Phase.Hiding);
  for (const event of ['mapped', 'move', 'click', 'leave']) {
    assert.equal(apply(state, event, view, 270, 200), null, event);
  }
  const closed = apply(state, 'hidden', view);
  assert.deepEqual(closed, { state: idle, reply: 'C' });
  assert.equal(apply(closed.state, 'hidden', view), null);
});

test('an unexpected compositor hide cancels the visible session', () => {
  const view = offer();
  const moved = apply(visible(view), 'move', view, 270, 200);
  assert.equal(moved.reply, '2');
  const closed = apply(moved.state, 'hidden', view);
  assert.deepEqual(closed, { state: idle, reply: 'c' });
  assert.equal(apply(closed.state, 'click', view, 270, 200), null);
});

test('a replaced window cannot acknowledge, close, or activate the replacement', () => {
  const first = offer();
  const second = offer();
  const hiding = apply(visible(first), 'click', first, 270, 200).state;
  const replacement = apply(hiding, 'offer', second).state;
  for (const event of ['mapped', 'hidden', 'disconnect', 'click']) {
    assert.equal(apply(replacement, event, first, 270, 200), null, event);
  }
  assert.equal(apply(replacement, 'mapped', second).reply, 'r');
});

test('a stationary clamped pointer never selects a slot and hover changes once', () => {
  const view = offer();
  const state = visible(view);
  const entered = apply(state, 'enter', view).state;
  assert.equal(apply(entered, 'move', view, 2, 398), null);
  const moved = apply(entered, 'move', view, 270, 200);
  assert.equal(moved.reply, '2');
  assert.equal(apply(moved.state, 'move', view, 270, 201), null);
  const leave = apply(moved.state, 'leave', view);
  assert.equal(leave.reply, 'n');
  assert.deepEqual(apply(leave.state, 'hidden', view), { state: idle, reply: 'c' });
  assert.deepEqual(apply(moved.state, 'click', view, 200, 200), leave);
  assert.deepEqual(apply(moved.state, 'cancel', view), leave);
});

test('a left click chooses its sector before or beyond the visible slot', () => {
  const view = offer();
  for (const [x, y] of [[235, 207], [367, 235]]) {
    const aimed = apply(visible(view), 'move', view, x, y);
    assert.equal(aimed.reply, '2');
    const clicked = apply(aimed.state, 'click', view, x, y);
    assert.equal(apply(clicked.state, 'hidden', view).reply, 'C');
  }
});

test('the full preview square fits at the supported minimum', () => {
  const view = offer();
  assert.deepEqual([view.centerX, view.centerY], [200, 200]);
  assert.equal(offer({ x: 2, y: 398 }, 399), null);
});

test('omarchy_opt_in_documentation', () => {
  const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');
  const readme = read('../../../../README.md');
  const configuration = read('../../../../docs/CONFIGURATION.md');
  assert.match(readme, /docs\/CONFIGURATION\.md#omarchy-shell-actions-ring/);
  const section = configuration.match(/^## Omarchy Shell Actions Ring\n([\s\S]*?)(?=^## )/m);
  assert.ok(section, 'central configuration heading');
  for (const token of ['omarchy-shell/README.md', 'OPENLOGI_OMARCHY_ACTIONS_RING=1',
    'OPENLOGI_OMARCHY_ACTIONS_RING=0', 'XDG_RUNTIME_DIR', 'HYPRLAND_INSTANCE_SIGNATURE',
    'ID=omarchy', 'actions-ring-renderer', 'bundled renderer']) {
    assert.ok(section[1].includes(token), token);
  }
});
