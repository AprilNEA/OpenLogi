pragma ComponentBehavior: Bound

import QtQuick
import Quickshell.Hyprland
import Quickshell.Io

Item {
  id: root

  property var shell: null
  property bool active: true
  property var request: null
  property var peer: null
  property bool ready: false
  readonly property string pluginId: "openlogi.actions-ring"
  readonly property string requestSocket: Hyprland.requestSocketPath

  function clear(socket) {
    if (peer !== socket) return
    peer = null
    ready = false
    request = null
    if (shell) shell.hide(pluginId)
  }

  function open(socket, line) {
    if (peer === socket || !shell) {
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
    if (!next || next.version !== 1 || !next.cursor
        || !Number.isFinite(next.cursor.x) || !Number.isFinite(next.cursor.y)
        || !Number.isFinite(next.radius) || next.radius <= 0
        || !Number.isFinite(next.slot_size) || next.slot_size <= 0
        || !Number.isFinite(next.dead_zone) || next.dead_zone <= 0
        || !Array.isArray(next.slots) || next.slots.length > 8
        || !next.slots.every(slot => slot && Number.isInteger(slot.index)
          && slot.index >= 0 && slot.index < 8 && typeof slot.label === "string"
          && Number.isFinite(slot.x) && Number.isFinite(slot.y))) {
      socket.connected = false
      return
    }
    const previous = peer
    peer = socket
    ready = false
    request = next
    if (previous) previous.connected = false
    if (!shell.summon(pluginId, "{}")) reject()
  }

  function send(event) {
    if (!peer || !peer.connected) return
    if (!ready && event !== "r") return
    if (event === "r") {
      if (ready) return
      ready = true
    }
    peer.write(event)
    peer.flush()
  }

  function reject() {
    if (!peer) return
    let socket = peer
    clear(socket)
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
      onConnectionStateChanged: if (!connected) root.clear(connection)
    }
  }
}
