'use strict';

const tauri = window.__TAURI__;
const invoke = tauri?.core?.invoke;
const listen = tauri?.event?.listen;

const frameCanvas = document.getElementById('frameCanvas');
const frameContext = frameCanvas.getContext('2d', { alpha: false });
const canvas = document.getElementById('overlayCanvas');
const context = canvas.getContext('2d');
const toolbar = document.getElementById('toolbar');
const drawToggle = document.getElementById('drawToggle');
const lensToggle = document.getElementById('lensToggle');
const closeButton = document.getElementById('closeButton');
const modeButtons = [...document.querySelectorAll('.tool-button[data-mode]')];

// Zero-copy WebView2 SharedBuffer receiver (registered before DOMContentLoaded so no frame is missed).
let pendingSharedFrame = null;
const sharedFrameWaiters = new Set();

function releaseSharedBuffer(buffer) {
  if (!buffer) return;
  try {
    window.chrome?.webview?.releaseBuffer?.(buffer);
  } catch {
    // Buffer already detached/released.
  }
}

window.chrome?.webview?.addEventListener('sharedbufferreceived', (event) => {
  let meta = event.additionalData;
  if (typeof meta === 'string') {
    try { meta = JSON.parse(meta); } catch { meta = null; }
  }
  const buffer = event.getBuffer?.();
  if (!buffer) return;
  if (meta?.kind !== 'overlay') {
    return;
  }
  if (pendingSharedFrame?.buffer) {
    releaseSharedBuffer(pendingSharedFrame.buffer);
  }
  pendingSharedFrame = { meta, buffer };
  for (const notify of sharedFrameWaiters) notify();
});

function takeSharedFrame(sessionId, timeoutMs = 150) {
  if (!window.chrome?.webview) return Promise.resolve(null);
  const consume = () => {
    if (pendingSharedFrame && pendingSharedFrame.meta?.session === sessionId) {
      const hit = pendingSharedFrame;
      pendingSharedFrame = null;
      return hit.buffer;
    }
    return null;
  };
  const immediate = consume();
  if (immediate) return Promise.resolve(immediate);
  return new Promise((resolve) => {
    let settled = false;
    const finish = (buffer) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      sharedFrameWaiters.delete(onBuffer);
      resolve(buffer);
    };
    const onBuffer = () => {
      const hit = consume();
      if (hit) finish(hit);
    };
    const timer = setTimeout(() => finish(null), timeoutMs);
    sharedFrameWaiters.add(onBuffer);
  });
}

const MODES = new Set(['rectangle', 'freeform', 'window', 'fullscreen']);
const LOUPE_SIZE = 108;
const LOUPE_OFFSET = 16;
const LOUPE_ZOOM = 8;
// Coordinates and colour sit in a label under the circle, where nothing crops them.
const LOUPE_LABEL_GAP = 6;
const LOUPE_LABEL_HEIGHT = 38;
const LOUPE_HEIGHT = LOUPE_SIZE + LOUPE_LABEL_GAP + LOUPE_LABEL_HEIGHT;
const BADGE_GAP = 8;
/** A press that moves less than this (frame pixels) is a click: with Alt it takes the region. */
const ALT_CLICK_SLOP = 3;

const state = {
  meta: null,
  frameCanvas: null,
  framePixels: null,
  sharedBuffer: null,
  mode: 'rectangle',
  metrics: {
    rect: { left: 0, top: 0, width: 1, height: 1 },
    sx: 1,
    sy: 1,
  },
  pointerImage: null,
  pointerEdge: null,
  pointerCss: null,
  dragPointerId: null,
  clickPointerId: null,
  drawPointerId: null,
  pendingDragEnd: null,
  toolbarLayoutKey: '',
  dragStart: null,
  // Modifiers held while dragging a rectangle (snap.js): Alt snaps its sides to edges, Shift keeps
  // a common proportion. `dragMemory` carries the held edges and proportion between moves;
  // `dragInfo` is what the last resolve applied, for the badge and the snapped-side marks.
  dragKeys: { alt: false, shift: false },
  dragMemory: null,
  dragInfo: null,
  // The frozen frame prepared for snapping (pixels, visible window faces, monitor scales).
  snapFrame: null,
  rectangle: null,
  freeformPoints: [],
  hoveredWindow: null,
  hoveredMonitor: null,
  // Rectangle mode with Alt held and no drag: the region under the pointer (snap.js regionAt).
  altHeld: false,
  altHover: null,
  showMagnifier: true,
  lensMode: false,
  inFlight: false,
  animationFrame: 0,
  refreshSequence: 0,
  accent: '',
};

function clamp(value, minimum, maximum) {
  return Math.min(Math.max(value, minimum), maximum);
}

function clampImagePoint(point) {
  if (!state.meta) {
    return { x: 0, y: 0 };
  }

  return {
    x: clamp(Math.round(point.x), 0, Math.max(0, state.meta.width - 1)),
    y: clamp(Math.round(point.y), 0, Math.max(0, state.meta.height - 1)),
  };
}

function updateCanvasMetrics() {
  const rect = canvas.getBoundingClientRect();
  state.metrics = {
    rect,
    sx: rect.width > 0 ? canvas.width / rect.width : 1,
    sy: rect.height > 0 ? canvas.height / rect.height : 1,
  };
}

/**
 * The pointer as a selection boundary: 0..width, so a drag to the very edge keeps the last row and
 * column (a selection's right and bottom are exclusive). `toImage` is the pixel under the pointer.
 */
function toEdge(event) {
  const { rect, sx, sy } = state.metrics;
  const width = state.meta?.width ?? 0;
  const height = state.meta?.height ?? 0;
  return {
    x: clamp(Math.round((event.clientX - rect.left) * sx), 0, width),
    y: clamp(Math.round((event.clientY - rect.top) * sy), 0, height),
  };
}

function toImage(event) {
  const { rect, sx, sy } = state.metrics;
  return clampImagePoint({
    x: Math.floor((event.clientX - rect.left) * sx),
    y: Math.floor((event.clientY - rect.top) * sy),
  });
}

function toCanvasCss(event) {
  const { rect } = state.metrics;
  return {
    x: clamp(event.clientX - rect.left, 0, rect.width),
    y: clamp(event.clientY - rect.top, 0, rect.height),
  };
}

function imageRectToCss(rectangle) {
  return {
    x: rectangle.x / state.metrics.sx,
    y: rectangle.y / state.metrics.sy,
    width: rectangle.width / state.metrics.sx,
    height: rectangle.height / state.metrics.sy,
  };
}

function imagePointToCss(point) {
  return {
    x: point.x / state.metrics.sx,
    y: point.y / state.metrics.sy,
  };
}

function isDragging() {
  return state.dragPointerId !== null;
}

function requestRedraw() {
  if (state.animationFrame) {
    return;
  }

  state.animationFrame = requestAnimationFrame(() => {
    state.animationFrame = 0;
    if (state.pendingDragEnd && state.dragPointerId !== null && state.dragStart && state.mode === 'rectangle') {
      const end = state.pendingDragEnd;
      state.pendingDragEnd = null;
      state.rectangle = dragRectangle(end);
    }
    redraw();
  });
}

// `--accent` is a light-dark() expression, which canvas cannot parse; resolving it through the
// computed `color` of the root yields a concrete rgb() value for the active scheme.
function refreshAccent() {
  const root = document.documentElement;
  const previous = root.style.color;
  root.style.color = 'var(--accent)';
  state.accent = getComputedStyle(root).color;
  root.style.color = previous;
}

function setCssDrawingSpace() {
  context.setTransform(state.metrics.sx, 0, 0, state.metrics.sy, 0, 0);
}

function beginRoundedRect(x, y, width, height, radius) {
  const safeRadius = Math.min(radius, width / 2, height / 2);
  context.beginPath();
  context.moveTo(x + safeRadius, y);
  context.arcTo(x + width, y, x + width, y + height, safeRadius);
  context.arcTo(x + width, y + height, x, y + height, safeRadius);
  context.arcTo(x, y + height, x, y, safeRadius);
  context.arcTo(x, y, x + width, y, safeRadius);
  context.closePath();
}

function pointInRect(point, rectangle) {
  return point.x >= rectangle.x
    && point.x < rectangle.x + rectangle.width
    && point.y >= rectangle.y
    && point.y < rectangle.y + rectangle.height;
}

/**
 * Whether the point is on the window itself: inside its rectangle but not in the cut-away part of a
 * rounded corner (Windows 11), where the window underneath shows through.
 */
function pointOnWindow(point, windowInfo) {
  if (!pointInRect(point, windowInfo)) return false;
  const radius = state.meta?.corner_radius ?? 0;
  if (radius <= 0) return true;
  const left = point.x - windowInfo.x;
  const right = windowInfo.x + windowInfo.width - 1 - point.x;
  const top = point.y - windowInfo.y;
  const bottom = windowInfo.y + windowInfo.height - 1 - point.y;
  const dx = Math.min(left, right);
  const dy = Math.min(top, bottom);
  if (dx >= radius || dy >= radius) return true;
  return (radius - dx) ** 2 + (radius - dy) ** 2 <= radius ** 2;
}

/** Every window under the point, topmost first. */
function windowsAt(point) {
  return state.meta?.windows?.filter((windowInfo) => pointOnWindow(point, windowInfo)) ?? [];
}

function firstWindowAt(point) {
  return windowsAt(point)[0] ?? null;
}

function monitorAt(point) {
  return state.meta?.monitors?.find((monitor) => pointInRect(point, monitor)) ?? null;
}

function preferredMonitor() {
  return state.hoveredMonitor
    ?? state.meta?.monitors?.find((monitor) => monitor.primary)
    ?? state.meta?.monitors?.[0]
    ?? null;
}

/** CSS bounds of the monitor containing `point` (image pixels), avoiding virtual-desktop dead space. */
function monitorCssBounds(point) {
  const { rect, sx, sy } = state.metrics;
  const monitor = (point && monitorAt(point)) ?? preferredMonitor();
  if (!monitor) {
    return { left: 0, top: 0, right: rect.width, bottom: rect.height };
  }
  return {
    left: clamp(monitor.x / sx, 0, rect.width),
    top: clamp(monitor.y / sy, 0, rect.height),
    right: clamp((monitor.x + monitor.width) / sx, 0, rect.width),
    bottom: clamp((monitor.y + monitor.height) / sy, 0, rect.height),
  };
}

/** The mode bar takes this share of its monitor's width, so it looks the same on every screen. */
const TOOLBAR_SHARE = 0.35;
/** ...but only ever smaller than its natural size, never below this (still readable on a laptop). */
const TOOLBAR_MIN_SCALE = 0.75;
const TOOLBAR_MAX_SCALE = 1;

function toolbarScale(monitor) {
  const monitorWidth = monitor.width / state.metrics.sx;
  const natural = toolbar.offsetWidth;
  if (!natural) return 1;
  return clamp((monitorWidth * TOOLBAR_SHARE) / natural, TOOLBAR_MIN_SCALE, TOOLBAR_MAX_SCALE);
}

function positionToolbar(monitor = preferredMonitor(), force = false) {
  if (!monitor || !state.meta) {
    return;
  }

  const { rect, sx, sy } = state.metrics;
  const key = `${monitor.index}:${rect.left}:${rect.top}:${rect.width}:${rect.height}:${sx.toFixed(3)}:${sy.toFixed(3)}`;
  if (!force && state.toolbarLayoutKey === key) {
    return;
  }
  state.toolbarLayoutKey = key;

  // Read natural layout dimensions once before writing styles to avoid forced reflows.
  const naturalWidth = toolbar.offsetWidth;
  const naturalHeight = toolbar.offsetHeight;
  const monitorWidth = monitor.width / sx;
  const scale = naturalWidth
    ? clamp((monitorWidth * TOOLBAR_SHARE) / naturalWidth, TOOLBAR_MIN_SCALE, TOOLBAR_MAX_SCALE)
    : 1;
  const monitorLeft = rect.left + monitor.x / sx;
  const monitorRight = monitorLeft + monitorWidth;
  const monitorTopEdge = rect.top + monitor.y / sy;
  const monitorBottomEdge = monitorTopEdge + monitor.height / sy;
  const monitorCenter = (monitorLeft + monitorRight) / 2;
  const monitorTop = monitorTopEdge + 18 * scale;
  const halfWidth = (naturalWidth * scale) / 2;
  const minLeft = Math.max(rect.left, monitorLeft) + halfWidth + 4;
  const maxLeft = Math.min(rect.left + rect.width, monitorRight) - halfWidth - 4;
  const left = minLeft <= maxLeft
    ? clamp(monitorCenter, minLeft, maxLeft)
    : monitorCenter;
  const maxTop = Math.max(monitorTopEdge + 4, Math.min(rect.top + rect.height, monitorBottomEdge) - naturalHeight * scale - 4);
  const top = clamp(monitorTop, Math.max(rect.top, monitorTopEdge) + 4, maxTop);

  toolbar.style.transform = `translateX(-50%) scale(${scale.toFixed(3)})`;
  toolbar.style.left = `${left}px`;
  toolbar.style.top = `${top}px`;
}

function updateHover(point) {
  state.hoveredWindow = state.mode === 'window' ? firstWindowAt(point) : null;
  state.hoveredMonitor = monitorAt(point);
  updateAltHover();
}

/** A press that has not moved yet (a click), measured from where the drag started. */
function dragIsClick() {
  return Boolean(state.dragStart && state.pointerEdge)
    && Math.abs(state.pointerEdge.x - state.dragStart.x) < ALT_CLICK_SLOP
    && Math.abs(state.pointerEdge.y - state.dragStart.y) < ALT_CLICK_SLOP;
}

/**
 * Alt + hover in rectangle mode offers the control, window content or window under the pointer.
 * While a press has not moved, the offer stays; once it turns into a drag, the drag wins.
 */
function updateAltHover() {
  if (state.mode !== 'rectangle' || !state.altHeld || !state.pointerImage) {
    state.altHover = null;
    return;
  }
  if (isDragging()) {
    if (!dragIsClick()) state.altHover = null;
    return;
  }
  state.altHover = regionAt(state.meta?.regions, state.pointerImage);
}

function regionLabel(region) {
  const kind = { control: 'Control', client: 'Window content', window: 'Window' }[region.kind] ?? 'Area';
  return String(region.width) + ' × ' + String(region.height) + ' · ' + kind;
}

/** The rectangle being dragged: proportional with Shift, snapped to edges with Alt (snap.js). */
function dragRectangle(end) {
  if (!state.snapFrame || !state.dragStart) {
    state.dragInfo = null;
    return normalizedRectangle(state.dragStart ?? end, end);
  }
  const result = resolveRectangleDrag(state.snapFrame, {
    anchor: state.dragStart,
    pointer: end,
    alt: state.dragKeys.alt,
    shift: state.dragKeys.shift,
    previous: state.dragMemory,
  });
  state.dragMemory = result.next;
  state.dragInfo = result;
  return result.rect;
}

/** The badge text for the rectangle: its size, the proportion kept and whether it snapped. */
function rectangleBadgeText(rectangle) {
  const info = isDragging() ? state.dragInfo : null;
  const parts = [String(rectangle.width) + ' × ' + String(rectangle.height)];
  if (info?.ratio) {
    parts.push(info.ratio.label);
  }
  if (info && Object.values(info.snappedSides).some(Boolean)) {
    parts.push('snapped');
  }
  return parts.join('  ·  ');
}

function normalizedRectangle(first, second) {
  return {
    x: Math.min(first.x, second.x),
    y: Math.min(first.y, second.y),
    width: Math.abs(second.x - first.x),
    height: Math.abs(second.y - first.y),
  };
}

function freeformBounds(points) {
  let minimumX = points[0].x;
  let maximumX = points[0].x;
  let minimumY = points[0].y;
  let maximumY = points[0].y;

  for (let index = 1; index < points.length; index += 1) {
    const point = points[index];
    minimumX = Math.min(minimumX, point.x);
    maximumX = Math.max(maximumX, point.x);
    minimumY = Math.min(minimumY, point.y);
    maximumY = Math.max(maximumY, point.y);
  }

  return {
    x: minimumX,
    y: minimumY,
    width: maximumX - minimumX,
    height: maximumY - minimumY,
  };
}

function revealRectangle(rectangle) {
  if (!state.frameCanvas || rectangle.width <= 0 || rectangle.height <= 0) {
    return;
  }
  // When Draw mode is inactive, punching a transparent hole reveals `#frameCanvas` directly with
  // zero pixel copy. During Draw mode, copy only the selection rectangle so pixelate (`blur`) can
  // sample real underlying screenshot pixels on `overlayCanvas`.
  if (OverlayDraw.isActive()) {
    context.drawImage(
      state.frameCanvas,
      rectangle.x,
      rectangle.y,
      rectangle.width,
      rectangle.height,
      rectangle.x,
      rectangle.y,
      rectangle.width,
      rectangle.height,
    );
  } else {
    context.clearRect(rectangle.x, rectangle.y, rectangle.width, rectangle.height);
  }
}

function beginImagePath(points, closePath) {
  context.beginPath();
  context.moveTo(points[0].x, points[0].y);
  for (let index = 1; index < points.length; index += 1) {
    context.lineTo(points[index].x, points[index].y);
  }
  if (closePath) {
    context.closePath();
  }
}

function revealFreeform(points) {
  if (!state.frameCanvas || points.length < 2) {
    return;
  }

  context.save();
  context.setTransform(1, 0, 0, 1, 0, 0);
  context.globalCompositeOperation = 'destination-out';
  beginImagePath(points, true);
  // Even-odd, like the backend's mask: a loop drawn twice shows exactly what will be saved.
  context.fill('evenodd');
  context.restore();
}

function drawSelectionBorder(rectangle) {
  const cssRect = imageRectToCss(rectangle);

  context.save();
  setCssDrawingSpace();
  context.lineJoin = 'miter';
  context.strokeStyle = state.accent;
  context.lineWidth = 2;
  context.strokeRect(cssRect.x, cssRect.y, cssRect.width, cssRect.height);
  context.strokeStyle = '#ffffff';
  context.lineWidth = 1;
  context.strokeRect(
    cssRect.x - 1.5,
    cssRect.y - 1.5,
    cssRect.width + 3,
    cssRect.height + 3,
  );
  drawSnappedSides(cssRect);
  context.restore();
}

/** A thicker line on each side that snapped to an edge, so it reads without relying on colour. */
function drawSnappedSides(cssRect) {
  const sides = isDragging() ? state.dragInfo?.snappedSides : null;
  if (!sides) {
    return;
  }
  const { x, y, width, height } = cssRect;
  const lines = {
    left: [x, y, x, y + height],
    right: [x + width, y, x + width, y + height],
    top: [x, y, x + width, y],
    bottom: [x, y + height, x + width, y + height],
  };
  context.strokeStyle = state.accent;
  context.lineWidth = 4;
  context.lineCap = 'square';
  for (const [side, [x1, y1, x2, y2]] of Object.entries(lines)) {
    if (sides[side]) {
      context.beginPath();
      context.moveTo(x1, y1);
      context.lineTo(x2, y2);
      context.stroke();
    }
  }
}

function beginCssFreeformPath(points) {
  const first = imagePointToCss(points[0]);
  context.beginPath();
  context.moveTo(first.x, first.y);
  for (let index = 1; index < points.length; index += 1) {
    const point = imagePointToCss(points[index]);
    context.lineTo(point.x, point.y);
  }
}

function drawFreeformOutline(points) {
  if (points.length < 2) {
    return;
  }

  context.save();
  setCssDrawingSpace();
  context.lineCap = 'round';
  context.lineJoin = 'round';

  beginCssFreeformPath(points);
  context.strokeStyle = 'rgba(255, 255, 255, 0.62)';
  context.lineWidth = 4;
  context.stroke();

  beginCssFreeformPath(points);
  context.strokeStyle = state.accent;
  context.lineWidth = 2;
  context.stroke();

  const first = imagePointToCss(points[0]);
  const last = imagePointToCss(points[points.length - 1]);
  context.beginPath();
  context.moveTo(last.x, last.y);
  context.lineTo(first.x, first.y);
  context.setLineDash([5, 4]);
  context.strokeStyle = state.accent;
  context.lineWidth = 1;
  context.stroke();
  context.restore();
}

function drawWindowBorder(windowInfo) {
  const cssRect = imageRectToCss(windowInfo);
  context.save();
  setCssDrawingSpace();
  context.strokeStyle = state.accent;
  context.lineWidth = 2;
  context.strokeRect(cssRect.x, cssRect.y, cssRect.width, cssRect.height);
  context.restore();
}

function badgeTextWidth(text, maximumWidth = Infinity) {
  context.save();
  setCssDrawingSpace();
  context.font = '12px "Segoe UI Variable Text", "Segoe UI", sans-serif';
  const width = Math.min(maximumWidth, Math.ceil(context.measureText(text).width) + 16);
  context.restore();
  return width;
}

function layoutSelectionBadge(rectangle, text) {
  const bounds = monitorCssBounds({
    x: rectangle.x + rectangle.width / 2,
    y: rectangle.y + rectangle.height / 2,
  });
  const cssRect = imageRectToCss(rectangle);
  const width = badgeTextWidth(text);
  const height = 24;

  let x = cssRect.x + cssRect.width - width;
  let y = cssRect.y + cssRect.height + BADGE_GAP;
  x = clamp(x, bounds.left + 4, Math.max(bounds.left + 4, bounds.right - width - 4));

  if (y + height > bounds.bottom - 4) {
    y = cssRect.y - height - BADGE_GAP;
  }
  if (y < bounds.top + 4) {
    y = clamp(
      cssRect.y + BADGE_GAP,
      bounds.top + 4,
      Math.max(bounds.top + 4, bounds.bottom - height - 4),
    );
  }

  return { x, y, width, height, text };
}

function layoutTitleBadge(rectangle, text) {
  const bounds = monitorCssBounds({
    x: rectangle.x + rectangle.width / 2,
    y: rectangle.y + rectangle.height / 2,
  });
  const cssRect = imageRectToCss(rectangle);
  const width = badgeTextWidth(text, Math.min(320, Math.max(80, bounds.right - bounds.left - 8)));
  const height = 24;
  const x = clamp(cssRect.x, bounds.left + 4, Math.max(bounds.left + 4, bounds.right - width - 4));
  let y = cssRect.y - height - BADGE_GAP;

  if (y < bounds.top + 4) {
    y = cssRect.y + BADGE_GAP;
  }
  y = clamp(y, bounds.top + 4, Math.max(bounds.top + 4, bounds.bottom - height - 4));

  return { x, y, width, height, text };
}

function fitText(text, maximumWidth) {
  if (context.measureText(text).width <= maximumWidth) {
    return text;
  }

  const ellipsis = '…';
  let end = text.length;
  while (
    end > 0
    && context.measureText(text.slice(0, end) + ellipsis).width > maximumWidth
  ) {
    end -= 1;
  }
  return text.slice(0, end) + ellipsis;
}

function drawBadge(badge) {
  context.save();
  setCssDrawingSpace();
  beginRoundedRect(badge.x, badge.y, badge.width, badge.height, 4);
  context.fillStyle = 'rgba(32, 32, 32, 0.9)';
  context.fill();
  context.strokeStyle = 'rgba(255, 255, 255, 0.1)';
  context.lineWidth = 1;
  context.stroke();

  context.beginPath();
  context.rect(badge.x + 7, badge.y, badge.width - 14, badge.height);
  context.clip();
  context.fillStyle = '#ffffff';
  context.font = '12px "Segoe UI Variable Text", "Segoe UI", sans-serif';
  context.textAlign = 'center';
  context.textBaseline = 'middle';
  const fittedText = fitText(badge.text, badge.width - 16);
  context.fillText(fittedText, badge.x + badge.width / 2, badge.y + badge.height / 2);
  context.restore();
}

function drawCrosshair() {
  if (!state.pointerCss || isDragging()) {
    return;
  }

  context.save();
  setCssDrawingSpace();
  context.beginPath();
  context.moveTo(0, state.pointerCss.y + 0.5);
  context.lineTo(state.metrics.rect.width, state.pointerCss.y + 0.5);
  context.moveTo(state.pointerCss.x + 0.5, 0);
  context.lineTo(state.pointerCss.x + 0.5, state.metrics.rect.height);
  context.strokeStyle = 'rgba(255, 255, 255, 0.35)';
  context.lineWidth = 1;
  context.stroke();
  context.restore();
}

function rectanglesOverlap(first, second) {
  return first.x < second.x + second.width
    && first.x + first.width > second.x
    && first.y < second.y + second.height
    && first.y + first.height > second.y;
}

function loupePosition(badge) {
  const pointer = state.pointerCss;
  const bounds = monitorCssBounds(state.pointerImage);
  const rawCandidates = [
    { x: pointer.x + LOUPE_OFFSET, y: pointer.y + LOUPE_OFFSET },
    { x: pointer.x - LOUPE_OFFSET - LOUPE_SIZE, y: pointer.y + LOUPE_OFFSET },
    { x: pointer.x + LOUPE_OFFSET, y: pointer.y - LOUPE_OFFSET - LOUPE_HEIGHT },
    { x: pointer.x - LOUPE_OFFSET - LOUPE_SIZE, y: pointer.y - LOUPE_OFFSET - LOUPE_HEIGHT },
  ];
  const minX = bounds.left;
  const minY = bounds.top;
  const maximumX = Math.max(minX, bounds.right - LOUPE_SIZE);
  const maximumY = Math.max(minY, bounds.bottom - LOUPE_HEIGHT);
  const candidates = rawCandidates.map((candidate) => ({
    x: clamp(candidate.x, minX, maximumX),
    y: clamp(candidate.y, minY, maximumY),
    width: LOUPE_SIZE,
    height: LOUPE_HEIGHT,
  })).concat([
    { x: minX, y: minY, width: LOUPE_SIZE, height: LOUPE_HEIGHT },
    { x: maximumX, y: minY, width: LOUPE_SIZE, height: LOUPE_HEIGHT },
    { x: minX, y: maximumY, width: LOUPE_SIZE, height: LOUPE_HEIGHT },
    { x: maximumX, y: maximumY, width: LOUPE_SIZE, height: LOUPE_HEIGHT },
  ]);

  if (badge) {
    const separated = candidates.find((candidate) => !rectanglesOverlap(candidate, badge));
    if (separated) {
      return separated;
    }
  }

  return candidates[0];
}

function pixelHex(point) {
  if (!state.framePixels || !state.meta) {
    return '#000000';
  }

  const offset = (point.y * state.meta.width + point.x) * 4;
  return '#' + [0, 1, 2]
    .map((channel) => state.framePixels[offset + channel].toString(16).padStart(2, '0'))
    .join('')
    .toUpperCase();
}

function drawMagnifier(selectionBadge) {
  if (
    !state.showMagnifier
    || !state.frameCanvas
    || !state.pointerImage
    || !state.pointerCss
    || isDragging()
    || (state.mode !== 'rectangle' && state.mode !== 'freeform')
  ) {
    return;
  }

  const position = loupePosition(selectionBadge);
  const centerX = position.x + LOUPE_SIZE / 2;
  const centerY = position.y + LOUPE_SIZE / 2;
  const sourceLeft = Math.max(0, state.pointerImage.x - 8);
  const sourceTop = Math.max(0, state.pointerImage.y - 8);
  const sourceRight = Math.min(state.meta.width, state.pointerImage.x + 9);
  const sourceBottom = Math.min(state.meta.height, state.pointerImage.y + 9);
  const destinationX = centerX + (sourceLeft - state.pointerImage.x - 0.5) * LOUPE_ZOOM;
  const destinationY = centerY + (sourceTop - state.pointerImage.y - 0.5) * LOUPE_ZOOM;

  context.save();
  setCssDrawingSpace();
  context.beginPath();
  context.arc(centerX, centerY, LOUPE_SIZE / 2 - 1, 0, Math.PI * 2);
  context.clip();
  context.fillStyle = 'rgba(32, 32, 32, 0.96)';
  context.fillRect(position.x, position.y, LOUPE_SIZE, LOUPE_SIZE);
  context.imageSmoothingEnabled = false;
  context.drawImage(
    state.frameCanvas,
    sourceLeft,
    sourceTop,
    sourceRight - sourceLeft,
    sourceBottom - sourceTop,
    destinationX,
    destinationY,
    (sourceRight - sourceLeft) * LOUPE_ZOOM,
    (sourceBottom - sourceTop) * LOUPE_ZOOM,
  );

  context.beginPath();
  for (let x = centerX - 4; x >= position.x; x -= LOUPE_ZOOM) {
    context.moveTo(x + 0.5, position.y);
    context.lineTo(x + 0.5, position.y + LOUPE_SIZE);
  }
  for (let x = centerX + 4; x <= position.x + LOUPE_SIZE; x += LOUPE_ZOOM) {
    context.moveTo(x + 0.5, position.y);
    context.lineTo(x + 0.5, position.y + LOUPE_SIZE);
  }
  for (let y = centerY - 4; y >= position.y; y -= LOUPE_ZOOM) {
    context.moveTo(position.x, y + 0.5);
    context.lineTo(position.x + LOUPE_SIZE, y + 0.5);
  }
  for (let y = centerY + 4; y <= position.y + LOUPE_SIZE; y += LOUPE_ZOOM) {
    context.moveTo(position.x, y + 0.5);
    context.lineTo(position.x + LOUPE_SIZE, y + 0.5);
  }
  context.strokeStyle = 'rgba(255, 255, 255, 0.1)';
  context.lineWidth = 1;
  context.stroke();

  context.beginPath();
  context.moveTo(centerX - 12, centerY);
  context.lineTo(centerX + 12, centerY);
  context.moveTo(centerX, centerY - 12);
  context.lineTo(centerX, centerY + 12);
  context.strokeStyle = state.accent;
  context.lineWidth = 1.5;
  context.stroke();
  context.strokeRect(centerX - 4, centerY - 4, 8, 8);

  context.restore();

  context.save();
  setCssDrawingSpace();
  context.beginPath();
  context.arc(centerX, centerY, LOUPE_SIZE / 2 - 1, 0, Math.PI * 2);
  context.strokeStyle = state.accent;
  context.lineWidth = 2;
  context.stroke();
  context.beginPath();
  context.arc(centerX, centerY, LOUPE_SIZE / 2, 0, Math.PI * 2);
  context.strokeStyle = '#ffffff';
  context.lineWidth = 1;
  context.stroke();
  context.restore();

  drawLoupeLabel(centerX, position.y + LOUPE_SIZE + LOUPE_LABEL_GAP);
}

/**
 * "x, y  #RRGGBB" in a card centred under the magnifier, with a swatch of the pixel's colour and
 * the C / T keys below it.
 */
function drawLoupeLabel(centerX, top) {
  const colour = pixelHex(state.pointerImage);
  const text = `${state.pointerImage.x}, ${state.pointerImage.y}  ${colour}`;
  const hint = 'C copy colour · T read text';
  const swatch = 10;
  context.save();
  setCssDrawingSpace();
  context.font = '11px "Segoe UI Variable Text", "Segoe UI", sans-serif';
  const width = Math.ceil(Math.max(
    context.measureText(text).width + swatch + 6,
    context.measureText(hint).width,
  )) + 24;
  const screenWidth = state.metrics.rect.width;
  const left = clamp(Math.round(centerX - width / 2), 2, Math.max(2, screenWidth - width - 2));
  context.beginPath();
  context.roundRect(left + 0.5, top + 0.5, width - 1, LOUPE_LABEL_HEIGHT - 1, 10);
  context.fillStyle = 'rgba(32, 32, 32, 0.94)';
  context.fill();
  context.strokeStyle = 'rgba(255, 255, 255, 0.16)';
  context.lineWidth = 1;
  context.stroke();
  const middle = top + 11;
  context.fillStyle = colour;
  context.fillRect(left + 10, middle - swatch / 2, swatch, swatch);
  context.strokeStyle = 'rgba(255, 255, 255, 0.5)';
  context.strokeRect(left + 10.5, middle - swatch / 2 + 0.5, swatch - 1, swatch - 1);
  context.fillStyle = '#ffffff';
  context.textAlign = 'left';
  context.textBaseline = 'middle';
  context.fillText(text, left + 10 + swatch + 6, middle + 0.5);
  context.fillStyle = 'rgba(255, 255, 255, 0.6)';
  context.fillText(hint, left + 10, top + 27.5);
  context.restore();
}

function redraw() {
  if (!state.meta || !state.frameCanvas) {
    return;
  }

  context.save();
  context.setTransform(1, 0, 0, 1, 0, 0);
  context.clearRect(0, 0, canvas.width, canvas.height);
  context.fillStyle = 'rgba(0, 0, 0, 0.42)';
  context.fillRect(0, 0, canvas.width, canvas.height);
  context.restore();

  let selectionBadge = null;

  if (state.mode === 'rectangle' && state.altHover && (!state.rectangle || dragIsClick())) {
    revealRectangle(state.altHover);
    drawWindowBorder(state.altHover);
    selectionBadge = layoutSelectionBadge(state.altHover, regionLabel(state.altHover));
    drawBadge(selectionBadge);
  } else if (state.mode === 'rectangle' && state.rectangle) {
    revealRectangle(state.rectangle);
    // Marks go on the bare picture, before the border and badge, so pixelate never picks them up.
    OverlayDraw.paint(context);
    drawSelectionBorder(state.rectangle);
    selectionBadge = layoutSelectionBadge(state.rectangle, rectangleBadgeText(state.rectangle));
    drawBadge(selectionBadge);
  } else if (state.mode === 'freeform' && state.freeformPoints.length > 1) {
    revealFreeform(state.freeformPoints);
    drawFreeformOutline(state.freeformPoints);
    const bounds = freeformBounds(state.freeformPoints);
    selectionBadge = layoutSelectionBadge(
      bounds,
      String(bounds.width) + ' × ' + String(bounds.height),
    );
    drawBadge(selectionBadge);
  } else if (state.mode === 'window' && state.hoveredWindow) {
    revealRectangle(state.hoveredWindow);
    drawWindowBorder(state.hoveredWindow);
    drawBadge(layoutTitleBadge(state.hoveredWindow, state.hoveredWindow.title || 'Window'));
  } else if (state.mode === 'fullscreen' && state.hoveredMonitor) {
    revealRectangle(state.hoveredMonitor);
    drawWindowBorder(state.hoveredMonitor);
    drawBadge(layoutSelectionBadge(
      state.hoveredMonitor,
      'Full screen — ' + String(state.hoveredMonitor.width)
        + ' × ' + String(state.hoveredMonitor.height),
    ));
  }

  if (!OverlayDraw.isActive()) {
    drawCrosshair();
    drawMagnifier(selectionBadge);
  }
}

function releasePointer(pointerId) {
  if (pointerId !== null && canvas.hasPointerCapture(pointerId)) {
    canvas.releasePointerCapture(pointerId);
  }
}

function clearSelection() {
  OverlayDraw.reset();
  releasePointer(state.dragPointerId);
  releasePointer(state.clickPointerId);
  state.dragPointerId = null;
  state.clickPointerId = null;
  state.dragStart = null;
  state.rectangle = null;
  state.freeformPoints = [];
  state.dragKeys = { alt: false, shift: false };
  state.dragMemory = null;
  state.dragInfo = null;
}

function updateModeControls() {
  document.body.dataset.mode = state.mode;
  for (const button of modeButtons) {
    button.setAttribute('aria-pressed', String(button.dataset.mode === state.mode));
  }
}

function setMode(nextMode) {
  if (state.inFlight || !MODES.has(nextMode)) {
    return;
  }

  clearSelection();
  state.mode = nextMode;
  state.hoveredWindow = state.pointerImage && nextMode === 'window'
    ? firstWindowAt(state.pointerImage)
    : null;
  state.hoveredMonitor = state.pointerImage
    ? monitorAt(state.pointerImage)
    : preferredMonitor();
  updateModeControls();
  positionToolbar();
  requestRedraw();
}

/** Keeps a selection drawn on in the overlay: its flattened pixels go to Snippy as raw RGBA. */
async function finishDrawn(rectangle, drawn) {
  if (!drawn) {
    finishRectangle(rectangle);
    return;
  }
  if (state.inFlight) return;
  setInFlight(true);
  try {
    await invoke('finish_drawn', drawn.pixels, {
      headers: {
        'snippy-session': String(state.meta?.session),
        'snippy-width': String(drawn.width),
        'snippy-height': String(drawn.height),
      },
    });
  } catch (error) {
    console.error('finish_drawn failed:', error);
    setInFlight(false);
    OverlayDraw.showBar();
    requestRedraw();
  }
}

function setInFlight(value) {
  state.inFlight = value;
  toolbar.setAttribute('aria-disabled', String(value));
}

async function finishCapture(command, argumentsObject = {}) {
  if (state.inFlight) {
    return;
  }

  setInFlight(true);
  try {
    // Every finish names the snip it belongs to; a stale overlay request is refused.
    const args = command === 'cancel_snip'
      ? argumentsObject
      : { ...argumentsObject, session: state.meta?.session };
    await invoke(command, args);
  } catch (error) {
    console.error(command + ' failed:', error);
    setInFlight(false);
    requestRedraw();
  }
}

function cancelSnip() {
  if (state.inFlight) {
    return;
  }
  if (typeof invoke !== 'function') {
    console.error('Cannot cancel snip: Tauri API unavailable.');
    return;
  }
  void finishCapture('cancel_snip');
}

function sanitizeRectangle(rectangle) {
  if (!state.meta) {
    return null;
  }

  const x = clamp(Math.round(rectangle.x), 0, Math.max(0, state.meta.width - 1));
  const y = clamp(Math.round(rectangle.y), 0, Math.max(0, state.meta.height - 1));
  const width = clamp(Math.round(rectangle.width), 0, state.meta.width - x);
  const height = clamp(Math.round(rectangle.height), 0, state.meta.height - y);
  return { x, y, width, height };
}

function finishRectangle(rectangle) {
  const safeRectangle = sanitizeRectangle(rectangle);
  if (!safeRectangle || safeRectangle.width < 3 || safeRectangle.height < 3) {
    cancelSnip();
    return;
  }

  void finishCapture('finish_rect', safeRectangle);
}

function simplifyFreeform(points) {
  if (points.length < 2) {
    return points.map(clampImagePoint);
  }

  const safePoints = points.map(clampImagePoint);
  const simplified = [safePoints[0]];
  for (let index = 1; index < safePoints.length - 1; index += 1) {
    const previous = simplified[simplified.length - 1];
    const point = safePoints[index];
    const deltaX = point.x - previous.x;
    const deltaY = point.y - previous.y;
    if (deltaX * deltaX + deltaY * deltaY >= 4) {
      simplified.push(point);
    }
  }
  simplified.push(safePoints[safePoints.length - 1]);
  return simplified;
}

function setLensMode(value) {
  state.lensMode = Boolean(value);
  lensToggle.setAttribute('aria-pressed', String(state.lensMode));
  document.body.dataset.lens = state.lensMode ? 'on' : 'off';
}

function finishLens(rectangle) {
  const safe = sanitizeRectangle(rectangle);
  if (!safe || safe.width < 3 || safe.height < 3) {
    cancelSnip();
    return;
  }
  releasePointer(state.dragPointerId);
  state.dragPointerId = null;
  state.dragStart = null;
  state.pendingDragEnd = null;
  void finishCapture('finish_lens', safe);
}

function finishFreeform(points) {
  const simplified = simplifyFreeform(points);
  const bounds = simplified.length > 0 ? freeformBounds(simplified) : null;
  if (
    simplified.length < 3
    || !bounds
    || bounds.width < 3
    || bounds.height < 3
  ) {
    cancelSnip();
    return;
  }

  if (state.lensMode) {
    finishLens(bounds);
    return;
  }

  void finishCapture('finish_freeform', {
    points: simplified.map((point) => [point.x, point.y]),
  });
}

/** The area T (scan) or P (Google Lens) reads: the selection, or the window/screen under the pointer. */
function scanArea() {
  if (state.mode === 'rectangle') {
    const rectangle = state.altHover && (!state.rectangle || dragIsClick()) ? state.altHover : state.rectangle;
    return rectangle && rectangle.width > 0 && rectangle.height > 0 ? rectangle : null;
  }
  if (state.mode === 'freeform') {
    return state.freeformPoints.length < 3 ? null : freeformBounds(state.freeformPoints);
  }
  if (state.mode === 'window') return state.hoveredWindow;
  return state.hoveredMonitor;
}

function flushPendingDrag() {
  if (state.mode === 'rectangle' && state.dragStart && state.pendingDragEnd) {
    state.rectangle = dragRectangle(state.pendingDragEnd);
    state.pendingDragEnd = null;
  }
}

function finishHoveredTarget() {
  if (state.mode === 'window' && state.hoveredWindow) {
    if (state.lensMode) finishLens(state.hoveredWindow);
    else void finishCapture('finish_window', { windowId: state.hoveredWindow.id });
  } else if (state.mode === 'fullscreen' && state.hoveredMonitor) {
    if (state.lensMode) finishLens(state.hoveredMonitor);
    else void finishCapture('finish_monitor', { monitorIndex: state.hoveredMonitor.index });
  }
}

function updatePointer(event) {
  if (!state.meta) {
    return;
  }
  state.pointerImage = toImage(event);
  state.pointerEdge = toEdge(event);
  state.pointerCss = toCanvasCss(event);
  state.altHeld = event.altKey;
  updateHover(state.pointerImage);
}

canvas.addEventListener('pointerdown', (event) => {
  if (state.inFlight || !state.meta || event.button !== 0 || !event.isPrimary) {
    return;
  }

  event.preventDefault();
  updatePointer(event);

  const drawOutcome = OverlayDraw.pointerDown(state.pointerImage, event);
  if (drawOutcome) {
    if (drawOutcome === 'stroke') {
      state.drawPointerId = event.pointerId;
      canvas.setPointerCapture(event.pointerId);
    }
    return;
  }

  if (state.mode === 'rectangle' || state.mode === 'freeform') {
    clearSelection();
    state.dragPointerId = event.pointerId;
    state.dragStart = state.pointerEdge;
    canvas.setPointerCapture(event.pointerId);

    if (state.mode === 'rectangle') {
      state.rectangle = normalizedRectangle(state.dragStart, state.dragStart);
    } else {
      state.freeformPoints = [state.dragStart];
    }
  } else {
    state.clickPointerId = event.pointerId;
    canvas.setPointerCapture(event.pointerId);
  }

  requestRedraw();
});

document.addEventListener('pointermove', (event) => {
  if (state.inFlight || !state.meta || !event.isPrimary) {
    return;
  }

  updatePointer(event);
  if (OverlayDraw.pointerMove(state.pointerImage)) {
    return;
  }

  if (event.pointerId === state.dragPointerId && state.dragStart) {
    if (state.mode === 'rectangle') {
      state.dragKeys = { alt: event.altKey, shift: event.shiftKey };
      // Defer snap.js edge scanning to the next animation frame so high-polling mice stay smooth.
      state.pendingDragEnd = state.pointerEdge;
    } else if (state.mode === 'freeform') {
      const previous = state.freeformPoints[state.freeformPoints.length - 1];
      if (!previous || previous.x !== state.pointerEdge.x || previous.y !== state.pointerEdge.y) {
        state.freeformPoints.push(state.pointerEdge);
      }
    }
  } else if (!isDragging()) {
    positionToolbar(state.hoveredMonitor ?? preferredMonitor());
  }

  requestRedraw();
});

canvas.addEventListener('pointerup', (event) => {
  if (state.inFlight || !state.meta || !event.isPrimary) {
    return;
  }
  if (OverlayDraw.isActive()) {
    updatePointer(event);
    if (event.pointerId === state.drawPointerId) {
      releasePointer(state.drawPointerId);
      state.drawPointerId = null;
    }
    OverlayDraw.pointerUp(state.pointerImage);
    return;
  }

  updatePointer(event);

  if (event.pointerId === state.dragPointerId) {
    releasePointer(state.dragPointerId);
    state.dragPointerId = null;
    state.pendingDragEnd = null;

    if (state.mode === 'rectangle' && state.dragStart && state.altHover && dragIsClick()) {
      // Alt + click: the control, window content or window under the pointer, exactly.
      const region = state.altHover;
      state.dragKeys = { alt: false, shift: false };
      state.dragMemory = null;
      state.dragInfo = null;
      state.altHover = null;
      const safe = sanitizeRectangle({ x: region.x, y: region.y, width: region.width, height: region.height });
      state.rectangle = safe;
      if (state.lensMode) finishLens(safe);
      else if (!OverlayDraw.begin(safe)) finishRectangle(safe);
    } else if (state.mode === 'rectangle' && state.dragStart) {
      state.dragKeys = { alt: event.altKey, shift: event.shiftKey };
      state.rectangle = dragRectangle(state.pointerEdge);
      state.dragKeys = { alt: false, shift: false };
      state.dragMemory = null;
      state.dragInfo = null;
      const safe = sanitizeRectangle(state.rectangle);
      state.rectangle = safe;
      // With Web Search on, send the area straight to Google Lens; with Draw on, keep it open for marks.
      if (state.lensMode) finishLens(safe);
      else if (!OverlayDraw.begin(safe)) finishRectangle(safe);
    } else if (state.mode === 'freeform') {
      const previous = state.freeformPoints[state.freeformPoints.length - 1];
      if (!previous || previous.x !== state.pointerEdge.x || previous.y !== state.pointerEdge.y) {
        state.freeformPoints.push(state.pointerEdge);
      }
      finishFreeform(state.freeformPoints);
    }

    state.dragStart = null;
  } else if (event.pointerId === state.clickPointerId) {
    releasePointer(state.clickPointerId);
    state.clickPointerId = null;
    finishHoveredTarget();
  }

  requestRedraw();
});

function handlePointerInterruption(event) {
  if (event.pointerId === state.drawPointerId) {
    releasePointer(state.drawPointerId);
    state.drawPointerId = null;
    OverlayDraw.cancelDraft();
    return;
  }
  if (event.pointerId !== state.dragPointerId && event.pointerId !== state.clickPointerId) {
    return;
  }
  state.pendingDragEnd = null;
  clearSelection();
  requestRedraw();
}

canvas.addEventListener('pointercancel', handlePointerInterruption);
canvas.addEventListener('lostpointercapture', handlePointerInterruption);

document.addEventListener('contextmenu', (event) => {
  event.preventDefault();
  cancelSnip();
});

/** Pressing or releasing Alt or Shift mid-drag applies at once, without waiting for the pointer. */
function updateSnapping(event) {
  const isAlt = event.key === 'Alt' || event.key === 'AltGraph'
    || event.code === 'AltLeft' || event.code === 'AltRight';
  const isShift = event.key === 'Shift' || event.code === 'ShiftLeft' || event.code === 'ShiftRight';
  if (!isAlt && !isShift) {
    return;
  }
  if (isAlt) {
    // Alt alone would otherwise hand the keyboard to the (invisible) window menu.
    event.preventDefault();
    state.altHeld = event.altKey;
    const before = state.altHover;
    updateAltHover();
    if (state.altHover !== before) requestRedraw();
  }
  if (state.mode !== 'rectangle' || !isDragging() || !state.dragStart || !state.pointerEdge) {
    return;
  }
  state.pendingDragEnd = null;
  state.dragKeys = { alt: event.altKey, shift: event.shiftKey };
  state.rectangle = dragRectangle(state.pointerEdge);
  requestRedraw();
}

document.addEventListener('keyup', updateSnapping);

// Alt released while the overlay was not focused never reaches keyup.
/**
 * Shift, Alt and Ctrl change what a drag does (proportion, snapping, Alt + hover); while one is
 * held the mode bar steps aside, so it never covers what is being snapped to.
 */
function updateToolbarHold(event) {
  toolbar.classList.toggle('is-held', event.shiftKey || event.altKey || event.ctrlKey);
}

document.addEventListener('keydown', updateToolbarHold);
document.addEventListener('keyup', updateToolbarHold);
// A key released outside the overlay never sends keyup; the next pointer move tells.
document.addEventListener('pointermove', updateToolbarHold);

window.addEventListener('blur', () => {
  toolbar.classList.remove('is-held');
  const hadDragKeys = state.dragKeys.alt || state.dragKeys.shift;
  state.dragKeys = { alt: false, shift: false };
  if (!state.altHeld && !state.altHover && !hadDragKeys) return;
  state.altHeld = false;
  state.altHover = null;
  requestRedraw();
});

document.addEventListener('keydown', (event) => {
  updateSnapping(event);
  if (event.repeat || state.inFlight) {
    return;
  }

  if (OverlayDraw.key(event)) {
    return;
  }

  if (event.key === 'Escape') {
    event.preventDefault();
    cancelSnip();
    return;
  }

  // Window mode: Tab / Shift+Tab steps through the windows stacked under the pointer.
  if (event.key === 'Tab' && state.mode === 'window' && state.pointerImage) {
    event.preventDefault();
    const stack = windowsAt(state.pointerImage);
    if (stack.length > 1) {
      const index = Math.max(0, stack.indexOf(state.hoveredWindow));
      const step = event.shiftKey ? -1 : 1;
      state.hoveredWindow = stack[(index + step + stack.length) % stack.length];
      requestRedraw();
    }
    return;
  }

  // R / F / W / S (region, free-form, window, screen) or 1–4 switch the mode. Physical keys, so
  // they work in any keyboard layout (R is К on a Russian one).
  const keyboardModes = {
    Digit1: 'rectangle', Numpad1: 'rectangle', KeyR: 'rectangle',
    Digit2: 'freeform', Numpad2: 'freeform', KeyF: 'freeform',
    Digit3: 'window', Numpad3: 'window', KeyW: 'window',
    Digit4: 'fullscreen', Numpad4: 'fullscreen', KeyS: 'fullscreen',
  };
  const modeKey = event.ctrlKey || event.altKey || event.metaKey ? null : event.code;
  if (modeKey && keyboardModes[modeKey]) {
    event.preventDefault();
    setMode(keyboardModes[modeKey]);
    return;
  }

  if (modeKey === 'KeyD') {
    event.preventDefault();
    drawToggle.click();
    return;
  }

  // C copies the colour under the pointer; T copies the text or QR codes in the area.
  if (modeKey === 'KeyC' && state.pointerImage) {
    event.preventDefault();
    void finishCapture('finish_colour', { x: state.pointerImage.x, y: state.pointerImage.y });
    return;
  }
  if (modeKey === 'KeyT') {
    event.preventDefault();
    flushPendingDrag();
    const area = scanArea() && sanitizeRectangle(scanArea());
    if (area && area.width > 0 && area.height > 0) {
      releasePointer(state.dragPointerId);
      state.dragPointerId = null;
      state.dragStart = null;
      state.pendingDragEnd = null;
      void finishCapture('finish_scan', area);
    }
    return;
  }

  // P uploads the area to Google Lens if one is active, or toggles Web Search mode before selecting.
  if (!event.ctrlKey && !event.metaKey && event.code === 'KeyP') {
    event.preventDefault();
    flushPendingDrag();
    const rawArea = scanArea();
    const area = rawArea && sanitizeRectangle(rawArea);
    if (area && area.width > 0 && area.height > 0) {
      releasePointer(state.dragPointerId);
      state.dragPointerId = null;
      state.dragStart = null;
      state.pendingDragEnd = null;
      void finishCapture('finish_lens', area);
    } else {
      setLensMode(!state.lensMode);
    }
    return;
  }

  if (event.ctrlKey && !event.altKey && !event.metaKey && event.code === 'KeyA' && state.mode === 'rectangle') {
    event.preventDefault();
    clearSelection();
    const monitor = preferredMonitor();
    if (monitor) {
      state.rectangle = sanitizeRectangle(monitor);
      requestRedraw();
    }
    return;
  }

  if (event.key === 'Enter') {
    // A focused toolbar button (mode, Close) handles Enter itself.
    if (event.target instanceof HTMLButtonElement) {
      return;
    }
    event.preventDefault();
    if (state.mode === 'rectangle' && state.rectangle) {
      releasePointer(state.dragPointerId);
      state.dragPointerId = null;
      state.dragStart = null;
      if (state.lensMode) finishLens(state.rectangle);
      else finishRectangle(state.rectangle);
    } else if (state.mode === 'freeform' && state.freeformPoints.length > 0) {
      releasePointer(state.dragPointerId);
      state.dragPointerId = null;
      state.dragStart = null;
      finishFreeform(state.freeformPoints);
    } else {
      finishHoveredTarget();
    }
  }
});

for (const button of modeButtons) {
  button.addEventListener('click', () => {
    setMode(button.dataset.mode);
  });
}

// Clicking Draw while Web Search is active switches back to Draw without turning a saved Draw off.
drawToggle.addEventListener('click', (event) => {
  if (!state.lensMode) return;
  setLensMode(false);
  if (drawToggle.getAttribute('aria-pressed') === 'true') {
    event.stopImmediatePropagation();
    if (event.detail > 0) drawToggle.blur();
  }
}, true);

lensToggle.addEventListener('click', () => {
  if (state.inFlight) return;
  flushPendingDrag();
  if (state.mode === 'rectangle' && state.rectangle && state.rectangle.width >= 3 && state.rectangle.height >= 3) {
    finishLens(state.rectangle);
    return;
  }
  setLensMode(!state.lensMode);
});

closeButton.addEventListener('click', cancelSnip);

// A mouse click on a bar button must not leave it focused: the overlay window is hidden and shown
// again for the next snip, and Chromium then draws the focus ring on that button. Keyboard use
// (Tab, Enter: a click with detail 0) keeps its focus.
toolbar.addEventListener('click', (event) => {
  if (event.detail > 0) event.target.closest('button')?.blur();
});

/** Nothing in the overlay keeps focus from the previous snip. */
function dropFocus() {
  if (document.activeElement instanceof HTMLElement && document.activeElement !== document.body) {
    document.activeElement.blur();
  }
}

window.addEventListener('resize', () => {
  updateCanvasMetrics();
  positionToolbar(preferredMonitor(), true);
  if (OverlayDraw.isActive()) OverlayDraw.reposition();
  requestRedraw();
});

function applyConfig(config) {
  state.showMagnifier = config?.appearance?.show_magnifier !== false;
  refreshAccent();
  requestRedraw();
}

async function loadConfig() {
  try {
    applyConfig(await invoke('get_config'));
  } catch {
    // The default preference remains active until a config-changed event arrives.
  }
}

/** Drops the frame copies while the overlay is hidden; a pending refresh becomes stale. */
function releaseFrame() {
  state.refreshSequence += 1;
  if (state.animationFrame) {
    cancelAnimationFrame(state.animationFrame);
    state.animationFrame = 0;
  }
  toolbar.classList.remove('is-held');
  setLensMode(false);
  dropFocus();
  clearSelection();
  releasePointer(state.drawPointerId);
  state.drawPointerId = null;
  state.pendingDragEnd = null;
  state.toolbarLayoutKey = '';
  state.meta = null;
  state.frameCanvas = null;
  state.snapFrame = null;
  state.framePixels = null;
  if (state.sharedBuffer) {
    releaseSharedBuffer(state.sharedBuffer);
    state.sharedBuffer = null;
  }
  state.pointerImage = null;
  state.pointerEdge = null;
  state.pointerCss = null;
  state.hoveredWindow = null;
  state.hoveredMonitor = null;
  state.altHeld = false;
  state.altHover = null;
  frameCanvas.width = 1;
  frameCanvas.height = 1;
  canvas.width = 1;
  canvas.height = 1;
  setInFlight(false);
}

/**
 * Waits until Chromium's GPU/compositor pipeline has actually rasterized and committed the painted
 * overlay frame while the window is staged invisibly at alpha 0. Prevents cold-wake black flashes
 * after long AFK or display sleep while keeping hot snips to ~16–32 ms.
 */
function waitForPaintedFrame(sequence) {
  return new Promise((resolve) => {
    let settled = false;
    let firstFrame = 0;
    let secondFrame = 0;
    const done = () => {
      if (settled) return;
      settled = true;
      clearTimeout(fallback);
      if (firstFrame) cancelAnimationFrame(firstFrame);
      if (secondFrame) cancelAnimationFrame(secondFrame);
      resolve();
    };
    // Flush Skia's GPU command buffer for both layers so a cold GPU wake finishes uploading the
    // desktop frame before we commit.
    try {
      frameContext.getImageData(0, 0, 1, 1);
      context.getImageData(0, 0, 1, 1);
    } catch {
      // Ignore readback failures; double-rAF still paces the compositor commit.
    }
    // If rAF is somehow throttled (e.g. a broken driver), never block past 2 s (well under Rust's
    // 6 s OVERLAY_READY_TIMEOUT). On a healthy visible WebView2, double-rAF resolves immediately
    // once the compositor commits the frame.
    const fallback = setTimeout(done, 2000);
    firstFrame = requestAnimationFrame(() => {
      firstFrame = 0;
      if (sequence !== state.refreshSequence) {
        done();
        return;
      }
      const prev = state.metrics.rect;
      updateCanvasMetrics();
      const next = state.metrics.rect;
      if (
        prev.width !== next.width
        || prev.height !== next.height
        || prev.left !== next.left
        || prev.top !== next.top
      ) {
        positionToolbar(preferredMonitor(), true);
        redraw();
      }
      secondFrame = requestAnimationFrame(() => {
        secondFrame = 0;
        done();
      });
    });
  });
}

async function refreshOverlay(isInitialLoad = false) {
  dropFocus();
  const sequence = state.refreshSequence + 1;
  state.refreshSequence = sequence;

  try {
    // Metadata first: its session number makes sure the pixels belong to the same snip.
    const meta = await invoke('overlay_metadata');
    if (sequence !== state.refreshSequence) {
      return;
    }
    const sharedBuffer = await takeSharedFrame(meta.session);
    const pixelBuffer = sharedBuffer ?? await invoke('overlay_pixels', { session: meta.session });

    if (sequence !== state.refreshSequence) {
      if (sharedBuffer) releaseSharedBuffer(sharedBuffer);
      return;
    }

    const width = Math.max(1, Math.trunc(meta.width));
    const height = Math.max(1, Math.trunc(meta.height));
    const pixels = new Uint8ClampedArray(pixelBuffer);
    if (pixels.byteLength !== width * height * 4) {
      if (sharedBuffer) releaseSharedBuffer(sharedBuffer);
      throw new Error(
        'Unexpected overlay pixel buffer length: ' + String(pixels.byteLength),
      );
    }

    if (state.sharedBuffer) {
      releaseSharedBuffer(state.sharedBuffer);
      state.sharedBuffer = null;
    }
    frameCanvas.width = width;
    frameCanvas.height = height;
    const imageData = new ImageData(pixels, width, height);
    frameContext.putImageData(imageData, 0, 0);

    clearSelection();
    state.meta = {
      ...meta,
      width,
      height,
      monitors: meta.monitors ?? [],
      windows: meta.windows ?? [],
      regions: meta.regions ?? [],
    };
    state.frameCanvas = frameCanvas;
    state.sharedBuffer = sharedBuffer;
    state.framePixels = imageData.data;
    state.snapFrame = prepareSnapFrame({
      pixels: imageData.data,
      width,
      height,
      windows: state.meta.windows,
      monitors: state.meta.monitors,
      scale: meta.scale,
    });
    state.mode = MODES.has(meta.mode) ? meta.mode : 'rectangle';
    state.pointerImage = null;
    state.pointerCss = null;
    state.hoveredWindow = null;
    state.altHeld = false;
    state.altHover = null;
    state.hoveredMonitor = state.meta.monitors.find((monitor) => monitor.primary)
      ?? state.meta.monitors[0]
      ?? null;
    setInFlight(false);

    canvas.width = width;
    canvas.height = height;
    updateCanvasMetrics();
    refreshAccent();
    updateModeControls();
    positionToolbar(preferredMonitor(), true);
    // Paint and wait for Chromium's GPU compositor to commit the frame while staged at alpha 0,
    // then let the backend flip the overlay opaque in a single DWM frame.
    redraw();
    await waitForPaintedFrame(sequence);
    if (sequence !== state.refreshSequence) {
      return;
    }
    await invoke('overlay_ready', { session: meta.session });
  } catch (error) {
    if (sequence !== state.refreshSequence) {
      return;
    }
    if (!isInitialLoad) {
      console.error('Failed to refresh the selection overlay:', error);
      try {
        await invoke('cancel_snip');
      } catch (cancelError) {
        console.error('Failed to cancel the broken selection overlay:', cancelError);
      }
    }
  }
}

document.addEventListener('DOMContentLoaded', async () => {
  if (typeof invoke !== 'function' || typeof listen !== 'function') {
    console.error('Tauri API unavailable. Escape and right-click cannot dismiss the overlay.');
    return;
  }

  try {
    await Promise.all([
      listen('overlay-refresh', () => {
        void refreshOverlay();
      }),
      listen('overlay-reset', () => {
        releaseFrame();
      }),
      listen('config-changed', (event) => {
        applyConfig(event.payload);
      }),
    ]);
  } catch (error) {
    console.error('Failed to register overlay listeners:', error);
  }

  const initialTasks = [loadConfig()];
  if (state.refreshSequence === 0) {
    initialTasks.push(refreshOverlay(true));
  }
  await Promise.allSettled(initialTasks);
});

OverlayDraw.init({
  state,
  context,
  requestRedraw,
  monitorBounds: monitorCssBounds,
  barScale: () => {
    const monitor = preferredMonitor();
    return monitor ? toolbarScale(monitor) : 1;
  },
  keep: (rectangle, drawn) => { void finishDrawn(rectangle, drawn); },
});
