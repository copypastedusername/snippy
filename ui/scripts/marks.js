'use strict';

// Drawing of annotation marks (pen, highlighter, line, arrow, box, ellipse, text, emoji, pixelate),
// shared by the editor and the snip overlay. A mark is a plain object in image pixels, drawn onto
// a canvas that already shows the picture.

const PIXEL_BLOCK = 10;

const textFont = (size) => `600 ${size}px "Segoe UI", "Segoe UI Emoji", sans-serif`;

/** Width of the contrasting text halo in image pixels, shared by canvas drawing and live inputs. */
const textStrokeWidth = (size) => Math.max(3, size / 7);

/** Resolves a mark's outline colour: explicit pick if set, otherwise the automatic contrasting halo. */
function outlineStrokeFor(color, outlineColor) {
  return typeof outlineColor === 'string' && outlineColor.trim() ? outlineColor.trim() : haloFor(color);
}

/** Styles a live text input/textarea so its colour and outline match `drawMark` while typing. */
function applyTextInputStyle(element, { color, outline, outlineColor = null, strokePx }) {
  element.style.color = color;
  element.style.caretColor = color;
  if (outline) {
    element.style.paintOrder = 'stroke fill';
    element.style.webkitTextStroke = `${strokePx.toFixed(2)}px ${outlineStrokeFor(color, outlineColor)}`;
  } else {
    element.style.paintOrder = '';
    element.style.webkitTextStroke = '';
  }
}

/** A contrasting halo colour for the outline option: dark around light colours and vice versa. */
function haloFor(color) {
  let hex = String(color || '').replace('#', '').trim();
  if (hex.length === 3) hex = hex.split('').map((c) => c + c).join('');
  if (!/^[0-9a-fA-F]{6}$/.test(hex)) return 'rgba(0,0,0,0.85)';
  const [r, g, b] = [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16));
  return (0.299 * r + 0.587 * g + 0.114 * b) > 150 ? 'rgba(0,0,0,0.85)' : 'rgba(255,255,255,0.95)';
}

/** Returns 'dark' for light swatch/pill fills (needs #111 ink) and 'light' for darker fills (#fff ink). */
function swatchContrast(color) {
  let hex = String(color || '').replace('#', '').trim();
  if (hex.length === 3) hex = hex.split('').map((c) => c + c).join('');
  if (!/^[0-9a-fA-F]{6}$/.test(hex)) return 'light';
  const [r, g, b] = [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16));
  return (0.299 * r + 0.587 * g + 0.114 * b) > 135 ? 'dark' : 'light';
}

function strokePath(target, mark, build) {
  target.lineCap = 'round';
  target.lineJoin = 'round';
  if (mark.outline) {
    target.strokeStyle = outlineStrokeFor(mark.color, mark.outlineColor);
    target.lineWidth = mark.width + Math.max(3, mark.width * 0.8);
    build(); target.stroke();
  }
  target.strokeStyle = mark.color;
  target.lineWidth = mark.width;
  build(); target.stroke();
}

function arrowHead(mark) {
  const angle = Math.atan2(mark.y2 - mark.y1, mark.x2 - mark.x1);
  const size = Math.max(10, mark.width * 3.2);
  return [
    [mark.x2 - size * Math.cos(angle - Math.PI / 7), mark.y2 - size * Math.sin(angle - Math.PI / 7)],
    [mark.x2, mark.y2],
    [mark.x2 - size * Math.cos(angle + Math.PI / 7), mark.y2 - size * Math.sin(angle + Math.PI / 7)],
  ];
}

function drawMark(target, mark) {
  target.save();
  switch (mark.type) {
    case 'pen':
    case 'highlighter': {
      if (mark.type === 'highlighter') { target.globalCompositeOperation = 'multiply'; target.globalAlpha = 0.45; }
      strokePath(target, mark.type === 'highlighter' ? { ...mark, outline: false } : mark, () => {
        target.beginPath();
        mark.points.forEach(([x, y], i) => (i ? target.lineTo(x, y) : target.moveTo(x, y)));
        if (mark.points.length === 1) target.lineTo(mark.points[0][0] + 0.01, mark.points[0][1]);
      });
      break;
    }
    case 'line':
      strokePath(target, mark, () => { target.beginPath(); target.moveTo(mark.x1, mark.y1); target.lineTo(mark.x2, mark.y2); });
      break;
    case 'arrow': {
      const head = arrowHead(mark);
      strokePath(target, mark, () => {
        target.beginPath(); target.moveTo(mark.x1, mark.y1); target.lineTo(mark.x2, mark.y2);
        target.moveTo(...head[0]); target.lineTo(...head[1]); target.lineTo(...head[2]);
      });
      break;
    }
    case 'rect':
    case 'ellipse': {
      const build = () => {
        target.beginPath();
        if (mark.type === 'rect') target.rect(mark.x, mark.y, mark.w, mark.h);
        else target.ellipse(mark.x + mark.w / 2, mark.y + mark.h / 2, Math.abs(mark.w / 2), Math.abs(mark.h / 2), 0, 0, Math.PI * 2);
      };
      if (mark.fill) { build(); target.fillStyle = mark.color; target.globalAlpha = 0.35; target.fill(); target.globalAlpha = 1; }
      strokePath(target, mark, build);
      break;
    }
    case 'text': {
      target.font = textFont(mark.size);
      target.textBaseline = 'top';
      mark.text.split('\n').forEach((line, i) => {
        const y = mark.y + i * mark.size * 1.2;
        if (mark.outline) {
          target.lineJoin = 'round';
          target.strokeStyle = outlineStrokeFor(mark.color, mark.outlineColor);
          target.lineWidth = textStrokeWidth(mark.size);
          target.strokeText(line, mark.x, y);
        }
        target.fillStyle = mark.color;
        target.fillText(line, mark.x, y);
      });
      break;
    }
    case 'emoji':
      // Segoe UI Emoji is a colour font; Chromium draws it in full colour, as Windows shows it.
      target.font = `${mark.size}px "Segoe UI Emoji", sans-serif`;
      target.textAlign = 'center';
      target.textBaseline = 'middle';
      target.fillText(mark.char, mark.x, mark.y);
      break;
    case 'blur':
      pixelate(target, mark);
      break;
    default:
      break;
  }
  target.restore();
}

/**
 * Hides an area by replacing it with coarse blocks, each the average of what is drawn there at
 * that moment: the picture and every mark drawn before this one, so a pen line under a pixelate
 * turns into blocks with the rest. The blocks are worked out in the canvas's own pixels, so the
 * zoomed editor, the overlay and the saved picture all match. Alpha is kept: the transparent
 * corners of a free-form snip must not turn into black blocks.
 */
function pixelate(target, mark) {
  const t = target.getTransform();
  const block = Math.max(PIXEL_BLOCK, Math.round(Math.min(mark.w, mark.h) / 12));
  const step = Math.max(1, block * t.a);
  const originX = t.a * mark.x + t.e;
  const originY = t.d * mark.y + t.f;
  const left = Math.max(0, Math.floor(originX));
  const top = Math.max(0, Math.floor(originY));
  const right = Math.min(target.canvas.width, Math.ceil(t.a * (mark.x + mark.w) + t.e));
  const bottom = Math.min(target.canvas.height, Math.ceil(t.d * (mark.y + mark.h) + t.f));
  if (right <= left || bottom <= top) return;
  const width = right - left;
  const pixels = target.getImageData(left, top, width, bottom - top).data;
  target.save();
  target.setTransform(1, 0, 0, 1, 0, 0);
  for (let by = originY; by < bottom; by += step) {
    for (let bx = originX; bx < right; bx += step) {
      const x0 = Math.max(left, Math.round(bx)); const x1 = Math.min(right, Math.round(bx + step));
      const y0 = Math.max(top, Math.round(by)); const y1 = Math.min(bottom, Math.round(by + step));
      if (x1 <= x0 || y1 <= y0) continue;
      let r = 0; let g = 0; let b = 0; let a = 0;
      for (let y = y0; y < y1; y += 1) {
        for (let x = x0, i = ((y - top) * width + (x0 - left)) * 4; x < x1; x += 1, i += 4) {
          const alpha = pixels[i + 3];
          r += pixels[i] * alpha; g += pixels[i + 1] * alpha; b += pixels[i + 2] * alpha; a += alpha;
        }
      }
      target.clearRect(x0, y0, x1 - x0, y1 - y0);
      if (a > 0) {
        const area = (x1 - x0) * (y1 - y0);
        target.fillStyle = `rgba(${Math.round(r / a)},${Math.round(g / a)},${Math.round(b / a)},${a / area / 255})`;
        target.fillRect(x0, y0, x1 - x0, y1 - y0);
      }
    }
  }
  target.restore();
}

/** Bounding box of a mark in image coordinates, shared by editor and overlay Draw mode. */
function markBounds(target, mark) {
  switch (mark.type) {
    case 'pen':
    case 'highlighter': {
      let minX = Infinity; let minY = Infinity; let maxX = -Infinity; let maxY = -Infinity;
      for (const [x, y] of mark.points) {
        if (x < minX) minX = x; if (x > maxX) maxX = x;
        if (y < minY) minY = y; if (y > maxY) maxY = y;
      }
      const pad = mark.width / 2;
      return { x: minX - pad, y: minY - pad, w: maxX - minX + 2 * pad, h: maxY - minY + 2 * pad };
    }
    case 'arrow':
    case 'line': {
      const pad = mark.width * 2;
      const x = Math.min(mark.x1, mark.x2);
      const y = Math.min(mark.y1, mark.y2);
      return { x: x - pad, y: y - pad, w: Math.abs(mark.x2 - mark.x1) + 2 * pad, h: Math.abs(mark.y2 - mark.y1) + 2 * pad };
    }
    case 'text': {
      target.save();
      target.font = textFont(mark.size);
      const lines = mark.text.split('\n');
      const w = Math.max(...lines.map((line) => target.measureText(line).width));
      target.restore();
      return { x: mark.x, y: mark.y, w, h: lines.length * mark.size * 1.2 };
    }
    case 'emoji':
      return { x: mark.x - mark.size / 2, y: mark.y - mark.size / 2, w: mark.size, h: mark.size };
    default:
      return { x: mark.x, y: mark.y, w: mark.w, h: mark.h };
  }
}

/** Distance from `p` to the segment a–b. */
function segmentDistance(p, ax, ay, bx, by) {
  const dx = bx - ax; const dy = by - ay;
  const length = dx * dx + dy * dy;
  const t = length ? Math.max(0, Math.min(1, ((p.x - ax) * dx + (p.y - ay) * dy) / length)) : 0;
  return Math.hypot(p.x - (ax + t * dx), p.y - (ay + t * dy));
}

/** Whether `point` touches what the mark actually draws (its stroke or filled area). */
function markTouches(target, mark, point, slack) {
  const reach = (mark.width ?? 0) / 2 + slack;
  switch (mark.type) {
    case 'pen':
    case 'highlighter': {
      if (mark.points.length === 1) return Math.hypot(point.x - mark.points[0][0], point.y - mark.points[0][1]) <= reach;
      for (let i = 1; i < mark.points.length; i += 1) {
        const [ax, ay] = mark.points[i - 1]; const [bx, by] = mark.points[i];
        if (segmentDistance(point, ax, ay, bx, by) <= reach) return true;
      }
      return false;
    }
    case 'line':
      return segmentDistance(point, mark.x1, mark.y1, mark.x2, mark.y2) <= reach;
    case 'arrow': {
      const head = arrowHead(mark);
      return segmentDistance(point, mark.x1, mark.y1, mark.x2, mark.y2) <= reach
        || segmentDistance(point, ...head[0], ...head[1]) <= reach
        || segmentDistance(point, ...head[2], ...head[1]) <= reach;
    }
    case 'rect': {
      const inside = point.x >= mark.x - reach && point.x <= mark.x + mark.w + reach
        && point.y >= mark.y - reach && point.y <= mark.y + mark.h + reach;
      if (!inside) return false;
      if (mark.fill) return true;
      const deep = point.x > mark.x + reach && point.x < mark.x + mark.w - reach
        && point.y > mark.y + reach && point.y < mark.y + mark.h - reach;
      return !deep;
    }
    case 'ellipse': {
      const rx = mark.w / 2; const ry = mark.h / 2;
      if (rx <= 0 || ry <= 0) return false;
      const dx = point.x - (mark.x + rx);
      const dy = point.y - (mark.y + ry);
      const outer = (dx / (rx + reach)) ** 2 + (dy / (ry + reach)) ** 2;
      if (outer > 1) return false;
      if (mark.fill) return true;
      const innerX = rx - reach;
      const innerY = ry - reach;
      if (innerX <= 0 || innerY <= 0) return true;
      return (dx / innerX) ** 2 + (dy / innerY) ** 2 >= 1;
    }
    default: {
      // Text, emoji and pixelated areas are solid: anywhere in their box counts.
      const b = markBounds(target, mark);
      return point.x >= b.x - slack && point.x <= b.x + b.w + slack
        && point.y >= b.y - slack && point.y <= b.y + b.h + slack;
    }
  }
}

/** Whether `point` lies inside an unfilled rectangle or ellipse (used as a fallback pass). */
function markInteriorContains(mark, point) {
  if (mark.type === 'rect' && !mark.fill) {
    return point.x >= mark.x && point.x <= mark.x + mark.w
      && point.y >= mark.y && point.y <= mark.y + mark.h;
  }
  if (mark.type === 'ellipse' && !mark.fill) {
    const rx = mark.w / 2; const ry = mark.h / 2;
    if (rx <= 0 || ry <= 0) return false;
    const dx = point.x - (mark.x + rx);
    const dy = point.y - (mark.y + ry);
    return (dx / rx) ** 2 + (dy / ry) ** 2 <= 1;
  }
  return false;
}

/**
 * Topmost mark index under `point`: checks exact strokes/solid marks first (so text or arrows
 * inside a hollow frame win), then falls back to the interior of hollow rectangles/ellipses so
 * empty frames are still easy to grab.
 */
function hitMark(target, marks, point, slack) {
  for (let index = marks.length - 1; index >= 0; index -= 1) {
    if (markTouches(target, marks[index], point, slack)) return index;
  }
  for (let index = marks.length - 1; index >= 0; index -= 1) {
    if (markInteriorContains(marks[index], point)) return index;
  }
  return null;
}

/** Returns a moved clone of `mark` translated by `(dx, dy)` in image pixels. */
function moveMark(mark, dx, dy) {
  const moved = structuredClone(mark);
  if (moved.points) moved.points = moved.points.map(([x, y]) => [x + dx, y + dy]);
  if ('x1' in moved) { moved.x1 += dx; moved.y1 += dy; moved.x2 += dx; moved.y2 += dy; }
  if ('x' in moved) { moved.x += dx; moved.y += dy; }
  return moved;
}
