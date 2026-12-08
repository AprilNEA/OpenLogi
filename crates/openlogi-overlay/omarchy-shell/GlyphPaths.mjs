// Convert the flat monochrome SVGs bundled with OpenLogi into Qt Quick paths.
// Other SVG features use the existing SVG image renderer.
function attributes(source, allowed) {
  const result = {};
  const remainder = source.replace(/\s+([\w:-]+)="([^"]*)"/g, (match, name, value) => {
    if (!allowed.includes(name)) return match;
    result[name] = value;
    return "";
  });
  return remainder.trim() ? null : result;
}

function outline(tag, a) {
  switch (tag) {
    case "path":
      if (!/^[Mm][\d\s.,eE+\-MmZzLlHhVvCcSsQqTtAa]+$/.test(a.d ?? "")) return "";
      return a.d.startsWith("m") ? "M0 0 " + a.d : a.d;
    case "line":
      return "M" + a.x1 + " " + a.y1 + "L" + a.x2 + " " + a.y2;
    case "polygon":
      return "M" + a.points + "Z";
    case "circle": {
      const [x, y, r] = [a.cx, a.cy, a.r].map(Number);
      return "M" + (x - r) + " " + y
        + "a" + r + " " + r + " 0 1 0 " + 2 * r + " 0"
        + "a" + r + " " + r + " 0 1 0 " + -2 * r + " 0Z";
    }
    case "rect": {
      const [x, y, width, height] = [a.x ?? 0, a.y ?? 0, a.width, a.height].map(Number);
      const rx = Math.min(width / 2, Number(a.rx ?? a.ry ?? 0));
      const ry = Math.min(height / 2, Number(a.ry ?? a.rx ?? 0));
      const right = x + width;
      const bottom = y + height;
      if (!rx || !ry) return "M" + x + " " + y + "H" + right + "V" + bottom + "H" + x + "Z";
      const arc = "A" + rx + " " + ry + " 0 0 1 ";
      return "M" + (x + rx) + " " + y + "H" + (right - rx) + arc + right + " " + (y + ry)
        + "V" + (bottom - ry) + arc + (right - rx) + " " + bottom
        + "H" + (x + rx) + arc + x + " " + (bottom - ry)
        + "V" + (y + ry) + arc + (x + rx) + " " + y + "Z";
    }
  }
  return "";
}

const geometry = {
  path: ["d", "fill-rule", "clip-rule"],
  line: ["x1", "y1", "x2", "y2"],
  polygon: ["points"],
  circle: ["cx", "cy", "r"],
  rect: ["x", "y", "width", "height", "rx", "ry"],
};
const paint = ["fill", "stroke"];

export function parseGlyph(svg) {
  const document = /^\s*<svg\b([^>]*)>([\s\S]*)<\/svg>\s*$/.exec(svg);
  if (!document) return null;
  const root = attributes(document[1], paint.concat([
    "xmlns", "width", "height", "viewBox", "class", "stroke-width", "stroke-linecap", "stroke-linejoin",
  ]));
  const viewBox = root?.viewBox?.trim().split(/[\s,]+/).map(Number);
  if (viewBox?.length !== 4 || !viewBox.every(Number.isFinite)
      || viewBox[2] <= 0 || viewBox[3] <= 0) return null;
  const roundStroke = root["stroke-linecap"] === "round" && root["stroke-linejoin"] === "round";
  const strokeWidth = Number(root["stroke-width"] ?? 1);
  if (!Number.isFinite(strokeWidth) || strokeWidth <= 0) return null;

  const elements = /<(path|line|polygon|circle|rect)\b([^>]*?)\/>/g;
  if (document[2].replace(elements, "").trim()) return null;
  const filled = [];
  const stroked = [];
  let fillRule;
  let onlyFilledCircles = true;
  let match;
  while ((match = elements.exec(document[2])) !== null) {
    const tag = match[1];
    const a = attributes(match[2], geometry[tag].concat(paint));
    if (!a) return null;
    const fill = a.fill ?? root.fill ?? "currentColor";
    const stroke = a.stroke ?? root.stroke ?? "none";
    if (![fill, stroke].every(color => color === "none" || color === "currentColor")) return null;
    if (stroke !== "none" && !roundStroke) return null;
    const path = outline(tag, a);
    if (!path || /NaN|Infinity|undefined/.test(path)) return null;
    if (fill !== "none") {
      const rule = a["fill-rule"] ?? "nonzero";
      if ((fillRule && fillRule !== rule) || !["nonzero", "evenodd"].includes(rule)) return null;
      // Only combine fills whose winding agrees at every overlap.
      if (filled.length > 0 && (!onlyFilledCircles || tag !== "circle" || rule !== "nonzero")) return null;
      fillRule = rule;
      onlyFilledCircles = onlyFilledCircles && tag === "circle";
      filled.push(path);
    }
    if (stroke !== "none") stroked.push(path);
  }
  if (!filled.length && !stroked.length) return null;
  return { viewBox, fill: filled.join(" "), stroke: stroked.join(" "), strokeWidth,
    oddEven: fillRule === "evenodd" };
}
