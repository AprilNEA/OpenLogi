pragma ComponentBehavior: Bound

import QtQuick
import Quickshell
import Quickshell.Wayland
import qs.Commons as Commons
import "Session.mjs" as Session

PanelWindow {
  id: panel
  required property var service
  required property var view
  readonly property var request: view.request
  readonly property bool owned: service.view?.peer === view.peer
  readonly property bool interactive: owned && service.session.phase === Session.Phase.Visible
  readonly property int hovered: interactive ? service.session.hovered : -1
  readonly property var aimedSlot: request.slots.find(slot => slot.index === hovered)
  readonly property bool lightPalette: Commons.Color.background.hslLightness > Commons.Color.foreground.hslLightness
  // Match the built-in ring's surface opacity with the shell's theme colors.
  readonly property color idleSlotFill: Commons.Util.alpha(Commons.Color.background, lightPalette ? 0.78 : 0.70)

  screen: view.screen
  visible: owned && (interactive || service.session.phase === Session.Phase.Mapping)
  color: "transparent"
  anchors { top: true; bottom: true; left: true; right: true }
  exclusionMode: ExclusionMode.Ignore
  WlrLayershell.layer: WlrLayer.Overlay
  WlrLayershell.namespace: "openlogi-omarchy-actions-ring"
  // Held-trigger activation is agent-owned and may happen before the
  // overlay sees a dismissal. Keep keyboard focus in the target app.
  WlrLayershell.keyboardFocus: WlrKeyboardFocus.None

  onBackingWindowVisibleChanged: {
    service.dispatch(backingWindowVisible ? 'mapped' : 'hidden', view)
  }

  MouseArea {
    anchors.fill: parent
    enabled: panel.interactive
    hoverEnabled: true
    acceptedButtons: Qt.LeftButton | Qt.RightButton
    onEntered: panel.service.dispatch('enter', panel.view)
    onPositionChanged: mouse => panel.service.dispatch('move', panel.view, mouse.x, mouse.y)
    onExited: panel.service.dispatch('leave', panel.view)
    onClicked: mouse => panel.service.dispatch(mouse.button === Qt.LeftButton ? 'click' : 'cancel',
      panel.view, mouse.x, mouse.y)
  }

  Rectangle {
    readonly property var slot: panel.aimedSlot
    visible: !!slot
    x: panel.view.centerX + (slot ? slot.x : 0) * (panel.request.dead_zone + 3)
    y: panel.view.centerY + (slot ? slot.y : 0) * (panel.request.dead_zone + 3) - height / 2
    width: panel.request.radius - panel.request.selected_slot_size / 2 - panel.request.dead_zone - 6
    height: 2
    radius: height / 2
    transformOrigin: Item.Left
    rotation: slot ? Math.atan2(slot.y, slot.x) * 180 / Math.PI : 0
    color: Commons.Color.accent
  }

  Rectangle {
    width: panel.request ? panel.request.dead_zone * 2 : 0
    height: width
    radius: width / 2
    x: panel.view.centerX - radius
    y: panel.view.centerY - radius
    color: Commons.Util.alpha(Commons.Color.background, panel.lightPalette ? 0.94 : 0.92)
    border.color: Commons.Util.alpha(Commons.Color.foreground, panel.lightPalette ? 0.10 : 0.12)
    ActionGlyph {
      anchors.centerIn: parent
      width: panel.request ? panel.request.cancel_glyph_size : 0
      height: width
      source: panel.request ? panel.request.cancel_icon : ""
      color: Commons.Color.foreground
    }
  }

  Item {
    id: preview
    readonly property var slot: panel.aimedSlot
    readonly property var place: slot ? slot.preview : null
    readonly property bool pointsUp: place && place.vertical === "after"
    readonly property real tailHeight: 5
    readonly property real horizontalPadding: 6

    visible: place !== null
    width: place ? Math.min(place.width, previewText.implicitWidth + 2 * horizontalPadding) : 0
    height: previewText.implicitHeight + 8
    x: {
      if (!place) return 0
      const alignment = place.horizontal === "before" ? place.width - width
        : place.horizontal === "centred" ? (place.width - width) / 2 : 0
      const left = panel.view.centerX - panel.request.diameter / 2 + place.left + alignment
      return Math.max(0, Math.min(panel.width - width, left))
    }
    y: {
      if (!place) return 0
      const alignment = pointsUp ? tailHeight : panel.request.preview_height - height - tailHeight
      const top = panel.view.centerY - panel.request.diameter / 2 + place.top + alignment
      return Math.max(0, Math.min(panel.height - height, top))
    }
    z: 1

    Rectangle {
      // The overlapping half sits behind the bubble, leaving a short tail
      // on the side facing the highlighted slot.
      readonly property real slotCenter: preview.slot
        ? panel.view.centerX + preview.slot.x * panel.request.radius : 0
      x: Math.max(4, Math.min(preview.width - width - 4, slotCenter - preview.x - width / 2))
      y: preview.pointsUp ? -width / 2 : preview.height - width / 2
      width: 8
      height: width
      rotation: 45
      color: Commons.Color.tooltip.border
    }

    Rectangle {
      anchors.fill: parent
      radius: 6
      color: Commons.Color.tooltip.background
      border.color: Commons.Color.tooltip.border

      Text {
        id: previewText
        anchors.centerIn: parent
        width: Math.max(0, preview.width - 2 * preview.horizontalPadding)
        text: preview.slot ? preview.slot.label : ""
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
        maximumLineCount: 2
        elide: Text.ElideRight
        font.pixelSize: 12
        font.weight: Font.Medium
        lineHeightMode: Text.FixedHeight
        lineHeight: 16
        color: Commons.Color.tooltip.text
      }
    }
  }

  Repeater {
    model: panel.request ? panel.request.slots : []
    delegate: Rectangle {
      id: button
      required property var modelData
      readonly property bool highlighted: panel.hovered === modelData.index
      width: panel.request ? (highlighted ? panel.request.selected_slot_size : panel.request.slot_size) : 0
      height: width
      radius: width / 2
      x: panel.view.centerX + modelData.x * (panel.request ? panel.request.radius : 0) - radius
      y: panel.view.centerY + modelData.y * (panel.request ? panel.request.radius : 0) - radius
      color: highlighted ? Commons.Color.accent : panel.idleSlotFill
      border.color: Commons.Color.foreground
      border.width: highlighted ? 2 : 0
      ActionGlyph {
        anchors.centerIn: parent
        width: panel.request ? (button.highlighted ? panel.request.selected_glyph_size : panel.request.glyph_size) : 0
        height: width
        fallbackSize: panel.request.selected_glyph_size
        source: button.modelData.icon
        color: button.highlighted ? Commons.Color.background : Commons.Color.foreground
      }
    }
  }
}
