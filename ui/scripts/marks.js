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
