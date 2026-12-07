pragma ComponentBehavior: Bound

import QtQuick
import QtQml.Models
import Quickshell

Item {
  id: root

  property var service: null
  readonly property var view: service ? service.view : null

  function open() { return true }

  function close() {
    if (view) service.dispatch('cancel', view)
    return true
  }

  Connections {
    target: Quickshell
    function onScreensChanged() {
      const current = root.view
      if (current && !Quickshell.screens.includes(current.screen))
        root.service.dispatch('disconnect', current)
    }
  }

  Instantiator {
    model: root.view ? [root.view] : []
    delegate: RingWindow {
      required property var modelData
      service: root.service
      view: modelData
    }
  }
}
