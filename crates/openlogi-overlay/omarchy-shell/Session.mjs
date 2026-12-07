// A view is a lease for one socket and one backing window. A callback from a
// discarded window can never change the phase of its replacement.
export const Phase = Object.freeze({ Idle: 0, Mapping: 1, Visible: 2, Hiding: 3 });
export const idle = Object.freeze({ phase: Phase.Idle });
const Pointer = Object.freeze({ Outside: 0, Stationary: 1, Aiming: 2 });

export function prepare(request, screen, output, peer) {
  const { diameter, cursor, radius, selected_slot_size } = request;
  const x = cursor.x - output.x;
  const y = cursor.y - output.y;
  if (screen.width < diameter || screen.height < diameter
      || x < 0 || y < 0 || x >= screen.width || y >= screen.height) return null;
  // Reserve the full native panel, including room for the hover preview.
  const half = diameter / 2;
  return {
    request, peer, screen, x, y,
    centerX: Math.max(half, Math.min(screen.width - half, x)),
    centerY: Math.max(half, Math.min(screen.height - half, y)),
    edge: radius + selected_slot_size / 2,
    slots: request.slots.reduce((mask, slot) => mask | (1 << slot.index), 0),
  };
}

function select(view, x, y) {
  const dx = x - view.centerX;
  const dy = y - view.centerY;
  if (dx * dx + dy * dy < view.request.dead_zone ** 2) return -1;
  // Protocol indexes are the eight 45-degree sectors clockwise from top.
  const index = (Math.round(Math.atan2(dx, -dy) * 4 / Math.PI) + 8) % 8;
  return (view.slots & (1 << index)) !== 0 ? index : -1;
}

function hide(view, terminal, reply) {
  const result = { state: { phase: Phase.Hiding, view, terminal } };
  if (reply) result.reply = reply;
  return result;
}

function dismiss(state) {
  return hide(state.view, 'c', state.hovered >= 0 ? 'n' : undefined);
}

function trackPointer(view, pointer, hovered) {
  return { phase: Phase.Visible, view, pointer, hovered };
}

export function transition(state, event) {
  const { type, view, x, y } = event;
  if (type === 'offer') return { state: { phase: Phase.Mapping, view } };
  if (state.phase === Phase.Idle || state.view.peer !== view.peer) return null;
  if (type === 'disconnect') return { state: idle };

  if (state.phase === Phase.Mapping) {
    if (type === 'cancel') return { state: idle };
    return type === 'mapped'
      ? { state: trackPointer(view, Pointer.Outside, -1), reply: 'r' }
      : null;
  }
  if (state.phase === Phase.Hiding) {
    return type === 'hidden' ? { state: idle, reply: state.terminal } : null;
  }
  switch (type) {
    case 'hidden':
      // The compositor can close a visible layer independently of the plugin.
      return { state: idle, reply: 'c' };
    case 'enter':
      return state.pointer === Pointer.Outside
        ? { state: trackPointer(view, Pointer.Stationary, state.hovered) }
        : null;
    case 'move': {
      // Qt delivers an initial position event under a stationary cursor.
      if (state.pointer !== Pointer.Aiming && (x - view.x) ** 2 + (y - view.y) ** 2 <= 4) return null;
      const hovered = select(view, x, y);
      if (hovered === state.hovered) {
        return state.pointer === Pointer.Aiming ? null : { state: trackPointer(view, Pointer.Aiming, hovered) };
      }
      return { state: trackPointer(view, Pointer.Aiming, hovered), reply: hovered < 0 ? 'n' : String(hovered) };
    }
    case 'click': {
      const index = select(view, x, y);
      const inside = (x - view.centerX) ** 2 + (y - view.centerY) ** 2 <= view.edge ** 2;
      return inside && index >= 0
        ? hide(view, String.fromCharCode(65 + index))
        : dismiss(state);
    }
    case 'leave':
      return state.pointer === Pointer.Outside ? null : dismiss(state);
    case 'cancel':
      return dismiss(state);
    default:
      return null;
  }
}
