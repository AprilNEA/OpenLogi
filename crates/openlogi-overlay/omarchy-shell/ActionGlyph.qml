pragma ComponentBehavior: Bound

import QtQuick
import QtQuick.Controls.impl as ControlsImpl
import QtQuick.Shapes
import "GlyphPaths.mjs" as GlyphPaths

Item {
  id: root
  required property string source
  required property color color
  property int fallbackSize: width
  readonly property string svgPrefix: "data:image/svg+xml;base64,"
  readonly property var glyph: source.startsWith(svgPrefix)
    ? GlyphPaths.parseGlyph(Qt.atob(source.slice(svgPrefix.length))) : null

  Loader {
    anchors.fill: parent
    active: root.source !== ""
    sourceComponent: root.glyph === null ? fallbackGlyph : vectorGlyph
  }

  Component {
    id: vectorGlyph

    Item {
      Shape {
        id: shape
        readonly property var box: root.glyph.viewBox
        width: box[2]
        height: box[3]
        x: (root.width - width * scale) / 2 - box[0] * scale
        y: (root.height - height * scale) / 2 - box[1] * scale
        scale: Math.min(root.width / width, root.height / height)
        transformOrigin: Item.TopLeft
        preferredRendererType: Shape.CurveRenderer

        ShapePath {
          fillColor: root.glyph.fill ? root.color : "transparent"
          fillRule: root.glyph.oddEven ? ShapePath.OddEvenFill : ShapePath.WindingFill
          strokeWidth: -1
          PathSvg { path: root.glyph.fill }
        }

        ShapePath {
          fillColor: "transparent"
          strokeColor: root.glyph.stroke ? root.color : "transparent"
          strokeWidth: root.glyph.strokeWidth
          capStyle: ShapePath.RoundCap
          joinStyle: ShapePath.RoundJoin
          PathSvg { path: root.glyph.stroke }
        }
      }
    }
  }

  Component {
    id: fallbackGlyph

    ControlsImpl.IconImage {
      sourceSize: Qt.size(root.fallbackSize, root.fallbackSize)
      source: root.source
      color: root.color
    }
  }
}
