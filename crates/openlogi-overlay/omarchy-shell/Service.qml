pragma ComponentBehavior: Bound

import QtQuick
import Quickshell
import Quickshell.Hyprland
import Quickshell.Io
import "Session.mjs" as Session

Item {
  id: root

  property var shell: null
  property bool active: true
  property var session: Session.idle
  readonly property var view: session.view ?? null
  readonly property string pluginId: "openlogi.actions-ring"
  readonly property string requestSocket: Hyprland.requestSocketPath

  function dispatch(type, target, x, y) {
    const before = session
    const result = Session.transition(before, { type, view: target, x, y })
    if (!result) return
    const peer = before.view?.peer
    // Send ready before enabling input and a terminal reply after unmapping.
    if (result.reply && peer?.connected) {
      peer.write(result.reply)
      if (session !== before) return
      peer.flush()
      // Socket errors can dispatch a disconnect before flush returns.
      if (session !== before) return
    }
    session = result.state
    if (peer?.connected && peer !== result.state.view?.peer) peer.connected = false
    if (peer && result.state.phase === Session.Phase.Idle && session === result.state && shell)
      shell.hide(pluginId)
  }

  function iconData(value) {
    return typeof value === "string" && value.startsWith("data:image/svg+xml;base64,")
  }

  function open(socket, line) {
    if (view?.peer === socket || !shell) {
      socket.connected = false
      return
    }
    let next
    try {
      next = JSON.parse(line)
    } catch (error) {
      socket.connected = false
      return
    }
    if (!next || next.version !== 2) {
      socket.connected = false
      return
    }
    // Startup discovery does not summon the overlay or replace a live lease.
    if (next.probe === true) {
      socket.write("p")
      socket.flush()
      socket.connected = false
      return
    }
    if (!next.cursor || !Number.isFinite(next.cursor.x) || !Number.isFinite(next.cursor.y)
        || ![next.diameter, next.preview_height, next.radius, next.slot_size,
             next.selected_slot_size, next.glyph_size, next.selected_glyph_size,
             next.dead_zone, next.cancel_glyph_size].every(size => Number.isFinite(size) && size > 0)
        || !iconData(next.cancel_icon) || !Array.isArray(next.slots) || next.slots.length > 8
        || !next.slots.every(slot => slot && Number.isInteger(slot.index)
          && slot.index >= 0 && slot.index < 8 && typeof slot.label === "string"
          && Number.isFinite(slot.x) && Number.isFinite(slot.y) && iconData(slot.icon)
          && slot.preview && Number.isFinite(slot.preview.left) && Number.isFinite(slot.preview.top)
          && Number.isFinite(slot.preview.width) && slot.preview.width > 0)) {
      socket.connected = false
      return
    }
    for (const screen of Quickshell.screens) {
      const output = Hyprland.monitorFor(screen)
      if (!output) continue
      const candidate = Session.prepare(next, screen, output, socket)
      if (!candidate) continue
      if (shell.summon(pluginId, "{}")) dispatch('offer', candidate)
      else socket.connected = false
      return
    }
    socket.connected = false
  }

  SocketServer {
    active: root.active && root.shell !== null && root.requestSocket !== ""
    path: root.requestSocket.replace(/\/[^/]+$/, "/olog-ring.sock")

    handler: Socket {
      id: connection
      parser: SplitParser {
        onRead: line => root.open(connection, line)
      }
      onConnectionStateChanged: {
        const current = root.view
        if (!connected && current?.peer === connection) root.dispatch('disconnect', current)
      }
    }
  }
}
