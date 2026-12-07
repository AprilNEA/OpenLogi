pragma ComponentBehavior: Bound

import QtQuick
import Quickshell
import Quickshell.Hyprland
import Quickshell.Wayland
import qs.Commons

Item {
  id: root

  property var shell: null
  property var service: null
  property var request: null
  property var targetScreen: null
  property real centerX: 0
  property real centerY: 0
  property real initialX: 0
  property real initialY: 0
  property bool pointerMoved: false
  property int populatedSlots: 0
  property int hovered: -1
  property string terminal: ""
  property bool showing: false
  property bool pointerEntered: false
  readonly property var aimedSlot: request ? request.slots.find(slot => slot.index === hovered) : undefined
  readonly property real edge: request ? request.radius + request.slot_size / 2 : 0

  function open() {
    let next = service && service.request
    if (!next || request === next) return
    let cursor = next.cursor
    for (let screen of Quickshell.screens) {
      let output = Hyprland.monitorFor(screen)
      if (!output || cursor.x < output.x || cursor.y < output.y
          || cursor.x >= output.x + screen.width || cursor.y >= output.y + screen.height)
        continue
      const screenChanged = targetScreen !== null && targetScreen !== screen
      const alreadyMappedHere = panel.backingWindowVisible && targetScreen === screen
      if (screenChanged) showing = false
      targetScreen = screen
      request = next
      initialX = cursor.x - output.x
      initialY = cursor.y - output.y
      centerX = screen.width < 2 * edge ? screen.width / 2 : Math.max(edge, Math.min(screen.width - edge, initialX))
      centerY = screen.height < 2 * edge ? screen.height / 2 : Math.max(edge, Math.min(screen.height - edge, initialY))
      pointerMoved = false
      terminal = ""
      pointerEntered = false
      populatedSlots = next.slots.reduce((mask, slot) => mask | (1 << slot.index), 0)
      hovered = -1
      if (screenChanged) {
        Qt.callLater(() => {
          if (request === next) showing = true
        })
      } else {
        showing = true
        // A replacement on the same output can reuse its mapped surface.
        if (alreadyMappedHere) service.send("r")
      }
      return
    }
    service.reject()
  }

  function close() {
    showing = false
    terminal = ""
    request = null
    targetScreen = null
    return true
  }

  function selectSlot(dx, dy) {
    if (!request) return -1
    if (dx * dx + dy * dy < request.dead_zone * request.dead_zone) return -1
    // Protocol indexes are the eight 45-degree sectors clockwise from top.
    let index = (Math.round(Math.atan2(dx, -dy) * 4 / Math.PI) + 8) % 8
    return (populatedSlots & (1 << index)) !== 0 ? index : -1
  }

  function hover(index) {
    if (!showing || hovered === index) return
    hovered = index
    service.send(index < 0 ? "n" : String(index))
  }

  function finish(event) {
    if (!showing) return
    terminal = event
    // Wait until the layer is hidden before a click can inject its action.
    showing = false
  }

  Connections {
    target: Quickshell
    function onScreensChanged() {
      if (root.targetScreen && !Quickshell.screens.includes(root.targetScreen)) root.finish("c")
    }
  }

  PanelWindow {
    id: panel
    screen: root.targetScreen
    visible: root.showing && root.targetScreen !== null
    color: "transparent"
    anchors { top: true; bottom: true; left: true; right: true }
    exclusionMode: ExclusionMode.Ignore
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.namespace: "openlogi-omarchy-actions-ring"
    // Held-trigger activation is agent-owned and may happen before the
    // overlay sees a dismissal. Keep keyboard focus in the target app.
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None

    onBackingWindowVisibleChanged: {
      if (backingWindowVisible && root.showing) {
        root.service.send("r")
      } else if (!backingWindowVisible && root.terminal !== "") {
        let event = root.terminal
        root.terminal = ""
        root.service.send(event)
      }
    }

    MouseArea {
      anchors.fill: parent
      enabled: root.showing
      hoverEnabled: true
      acceptedButtons: Qt.LeftButton | Qt.RightButton
      onEntered: root.pointerEntered = true
      onPositionChanged: mouse => {
        if (!root.pointerMoved) {
          let dx = mouse.x - root.initialX
          let dy = mouse.y - root.initialY
          // Qt sends a position event when the layer first appears under
          // a stationary cursor. A clamped ring must not arm a slot then.
          if (dx * dx + dy * dy <= 4) return
          root.pointerMoved = true
        }
        root.hover(root.selectSlot(mouse.x - root.centerX, mouse.y - root.centerY))
      }
      onExited: {
        if (!root.showing || !root.pointerEntered) return
        root.hover(-1)
        root.finish("c")
      }
      onClicked: mouse => {
        let dx = mouse.x - root.centerX
        let dy = mouse.y - root.centerY
        let index = root.selectSlot(dx, dy)
        let inside = dx * dx + dy * dy <= root.edge * root.edge
        root.finish(mouse.button === Qt.LeftButton && inside && index >= 0
          ? String.fromCharCode(65 + index) : "c")
      }
    }

    Rectangle {
      width: root.request ? root.request.dead_zone * 2 : 0
      height: width
      radius: width / 2
      x: root.centerX - radius
      y: root.centerY - radius
      color: Color.background
      border.color: Color.foreground
      Text {
        anchors.centerIn: parent
        text: "×"
        color: Color.foreground
      }
    }

    Rectangle {
      visible: root.aimedSlot !== undefined
      width: Math.min(200, fullLabel.implicitWidth + 16)
      height: fullLabel.implicitHeight + 8
      radius: 6
      x: Math.max(0, Math.min(panel.width - width, root.centerX - width / 2))
      y: root.centerY + root.edge + height <= panel.height
        ? root.centerY + root.edge : Math.max(0, root.centerY - root.edge - height)
      z: 1
      color: Color.background
      border.color: Color.accent
      Text {
        id: fullLabel
        anchors.centerIn: parent
        width: Math.min(184, implicitWidth)
        text: root.aimedSlot ? root.aimedSlot.label : ""
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
        maximumLineCount: 3
        elide: Text.ElideRight
        color: Color.foreground
      }
    }

    Repeater {
      model: root.request ? root.request.slots : []
      delegate: Rectangle {
        id: button
        required property var modelData
        readonly property bool highlighted: root.hovered === modelData.index
        width: root.request ? root.request.slot_size : 0
        height: width
        radius: width / 2
        x: root.centerX + modelData.x * (root.request ? root.request.radius : 0) - radius
        y: root.centerY + modelData.y * (root.request ? root.request.radius : 0) - radius
        color: highlighted ? Color.accent : Color.background
        border.color: highlighted ? Color.accent : Color.foreground
        Text {
          anchors.centerIn: parent
          width: Math.max(0, button.width - 8)
          text: button.modelData.label
          textFormat: Text.PlainText
          color: button.highlighted ? Color.background : Color.foreground
          elide: Text.ElideRight
          horizontalAlignment: Text.AlignHCenter
        }
      }
    }
  }
}
