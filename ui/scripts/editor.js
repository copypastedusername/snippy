'use strict';

// Snippy annotation editor. Every mark is a vector object in image coordinates, drawn over the
// untouched original; the image is flattened only when copied or saved. History stores whole
// document snapshots (marks + crop), which keeps undo trivially correct.

const tauri = window.__TAURI__;
const invoke = tauri?.core?.invoke;
const listen = tauri?.event?.listen;

// Zero-copy WebView2 SharedBuffer receiver for editor images (falls back to `editor_pixels` IPC).
let pendingSharedEditorFrame = null;
const sharedEditorWaiters = new Set();

function releaseSharedBuffer(buffer) {
  if (!buffer) return;
  try {
    window.chrome?.webview?.releaseBuffer?.(buffer);
  } catch {
    // Already released or detached.
  }
}

window.chrome?.webview?.addEventListener('sharedbufferreceived', (event) => {
  let meta = event.additionalData;
  if (typeof meta === 'string') {
    try { meta = JSON.parse(meta); } catch { meta = null; }
  }
  const buffer = event.getBuffer?.();
  if (!buffer || meta?.kind !== 'editor') return;
  if (pendingSharedEditorFrame?.buffer) {
    releaseSharedBuffer(pendingSharedEditorFrame.buffer);
  }
  pendingSharedEditorFrame = { meta, buffer };
  for (const notify of sharedEditorWaiters) notify();
});

function takeSharedEditorFrame(documentId, timeoutMs = 150) {
  if (!window.chrome?.webview) return Promise.resolve(null);
  const consume = () => {
    if (pendingSharedEditorFrame && pendingSharedEditorFrame.meta?.document === documentId) {
      const hit = pendingSharedEditorFrame;
      pendingSharedEditorFrame = null;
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
      sharedEditorWaiters.delete(onBuffer);
      resolve(buffer);
    };
    const onBuffer = () => {
      const hit = consume();
      if (hit) finish(hit);
    };
    const timer = setTimeout(() => finish(null), timeoutMs);
    sharedEditorWaiters.add(onBuffer);
  });
}

const PREFS_KEY = 'snippy-editor';
const COLORS = ['#ff3b30', '#ff9500', '#ffcc00', '#34c759', '#0a84ff', '#af52de', '#ffffff', '#1c1c1e'];
const EMOJI = [
  '👍', '👎', '👏', '🙌', '👀', '💯', '🔥', '⭐',
  '✅', '❌', '❓', '❗', '⚠️', '💡', '📌', '🎯',
  '😀', '😂', '😍', '🤔', '😮', '😢', '😡', '🥳',
  '❤️', '💔', '👉', '👈', '👆', '👇', '🚀', '🎉',
];
// Matches real emoji graphemes (pictographs, flag pairs, keycaps) and rejects plain letters/digits.
const EMOJI_PATTERN = /\p{Extended_Pictographic}|\p{Regional_Indicator}{2}|^[#*0-9]\uFE0F?\u20E3$/u;
const GRAPHEME_SEGMENTER = new Intl.Segmenter(undefined, { granularity: 'grapheme' });

function lastEmoji(text) {
  if (typeof text !== 'string' || !text) return null;
  const graphemes = [...GRAPHEME_SEGMENTER.segment(text)];
  for (let i = graphemes.length - 1; i >= 0; i -= 1) {
    const segment = graphemes[i].segment.trim();
    if (segment && EMOJI_PATTERN.test(segment)) return segment;
  }
  return null;
}
const TOOLS = ['select', 'pen', 'highlighter', 'arrow', 'line', 'rect', 'ellipse', 'text', 'emoji', 'blur', 'crop'];
// Physical key codes so shortcuts work on Russian and every other non-Latin keyboard layout.
const TOOL_CODES = {
  KeyV: 'select', KeyP: 'pen', KeyH: 'highlighter', KeyA: 'arrow', KeyL: 'line',
  KeyR: 'rect', KeyE: 'ellipse', KeyT: 'text', KeyM: 'emoji', KeyB: 'blur', KeyC: 'crop',
};
const STROKE_TOOLS = new Set(['pen', 'highlighter', 'arrow', 'line', 'rect', 'ellipse']);
const OUTLINE_TOOLS = new Set(['arrow', 'line', 'rect', 'ellipse', 'text', 'pen']);
const HISTORY_LIMIT = 100;
const MIN_ZOOM = 0.1;
const MAX_ZOOM = 8;

const $ = (id) => document.getElementById(id);
const el = {
  stage: $('stage'), sheet: $('sheet'), canvas: $('canvas'), textLayer: $('textLayer'), textEditor: $('textEditor'),
  optionsBar: $('optionsBar'),
  colors: $('colorOptions'), widthOption: $('widthOption'), widthLabel: $('widthLabel'), widthRange: $('widthRange'),
  widthValue: $('widthValue'), outlineOption: $('outlineOption'), outlineSwitch: $('outlineSwitch'),
  outlineColorSwatch: $('outlineColorSwatch'), outlineColorInput: $('outlineColorInput'), outlineAutoButton: $('outlineAutoButton'),
  fillOption: $('fillOption'), fillSwitch: $('fillSwitch'), emojiOption: $('emojiOption'), emojiButton: $('emojiButton'),
  emojiCurrent: $('emojiCurrent'), emojiPicker: $('emojiPicker'), emojiGrid: $('emojiGrid'), emojiInput: $('emojiInput'),
  cropOption: $('cropOption'), ocrOption: $('ocrOption'), ocrLanguage: $('ocrLanguage'), ocrStatus: $('ocrStatus'),
  copyQrButton: $('copyQrButton'), openQrLinkButton: $('openQrLinkButton'),
  textButton: $('textButton'), zoomLabel: $('zoomLabel'), status: $('status'), undo: $('undoButton'), redo: $('redoButton'),
};
const ctx = el.canvas.getContext('2d');

/** Tool settings survive restarts (the Windows tool forgets them). */
const prefs = Object.assign({
  tool: 'arrow', color: COLORS[0], width: 4, outline: true, outlineColor: null, fill: false, textSize: 28, emojiSize: 64,
  emoji: '👍', ocrLanguage: '',
}, readPrefs());
// Self-heal any non-emoji character previously saved into localStorage.
prefs.emoji = lastEmoji(prefs.emoji) ?? EMOJI[0];

const doc = { id: null, base: null, width: 0, height: 0, name: '', marks: [], crop: null };
const view = { zoom: 1, fit: true };
const history = { past: [], future: [] };
/** Each history entry gets a revision number; the saved one is remembered to know what is unsaved. */
let nextRevision = 1;
let savedRevision = 0;
let reportedUnsaved = false;
let exportingDocumentId = null;
let ocrRequest = 0; // counts text recognition requests, so only the latest one's answer is shown
let selection = null; // index into doc.marks
let draft = null; // mark being drawn, or { kind: 'crop' | 'move', ... }
let cropDraft = null;
let ocr = { active: false, result: null, qr: [], language: null };
let loadGeneration = 0; // counts loaded pictures, so a late text result for an older one is dropped
let colorPreview = null; // { index, before } while native color picker is open

function readPrefs() {
  try { return JSON.parse(localStorage.getItem(PREFS_KEY)) || {}; } catch { return {}; }
}
function savePrefs() {
  try { localStorage.setItem(PREFS_KEY, JSON.stringify(prefs)); } catch { /* storage unavailable */ }
}

function setStatus(message, isError = false) {
  el.status.textContent = message;
  el.status.classList.toggle('error', isError);
}
const errorText = (error) => (typeof error === 'string' ? error : error?.message ?? String(error));

// ---------- geometry ----------

const area = () => doc.crop ?? { x: 0, y: 0, w: doc.width, h: doc.height };

function toImage(event) {
  const rect = el.canvas.getBoundingClientRect();
  const a = area();
  return { x: a.x + (event.clientX - rect.left) / view.zoom, y: a.y + (event.clientY - rect.top) / view.zoom };
}

function normalizeRect(x1, y1, x2, y2) {
  return { x: Math.min(x1, x2), y: Math.min(y1, y2), w: Math.abs(x2 - x1), h: Math.abs(y2 - y1) };
}

/** Bounding box, hit testing, and moving delegate to shared helpers in marks.js. */
const bounds = (mark) => markBounds(ctx, mark);
const hit = (point) => hitMark(ctx, doc.marks, point, 6 / view.zoom);

// ---------- drawing ----------

/** Paints the document (and editing chrome) at the current zoom. */
function render() {
  if (!doc.base) return;
  view.zoom = Math.min(view.zoom, maxZoom()); // a monitor with a higher scale may lower the cap
  const a = area();
  const dpr = window.devicePixelRatio || 1;
  const cssW = Math.max(1, Math.round(a.w * view.zoom));
  const cssH = Math.max(1, Math.round(a.h * view.zoom));
  const backingW = Math.round(cssW * dpr);
  const backingH = Math.round(cssH * dpr);
  if (el.canvas.width !== backingW || el.canvas.height !== backingH) {
    el.canvas.width = backingW; el.canvas.height = backingH;
  }
  const cssWidthPx = `${cssW}px`;
  const cssHeightPx = `${cssH}px`;
  if (el.canvas.style.width !== cssWidthPx || el.canvas.style.height !== cssHeightPx) {
    el.canvas.style.width = cssWidthPx; el.canvas.style.height = cssHeightPx;
    el.sheet.style.width = cssWidthPx; el.sheet.style.height = cssHeightPx;
  }
  ctx.setTransform(dpr * view.zoom, 0, 0, dpr * view.zoom, -a.x * dpr * view.zoom, -a.y * dpr * view.zoom);
  ctx.imageSmoothingEnabled = view.zoom < 1;
  ctx.clearRect(a.x, a.y, a.w, a.h);
  ctx.drawImage(doc.base, 0, 0);
  doc.marks.forEach((mark) => drawMark(ctx, mark));
  if (draft?.mark) drawMark(ctx, draft.mark);

  const px = 1 / view.zoom;
  if (selection !== null && doc.marks[selection]) {
    const b = bounds(doc.marks[selection]);
    ctx.save(); ctx.setLineDash([4 * px, 3 * px]); ctx.lineWidth = px; ctx.strokeStyle = '#4cc2ff';
    ctx.strokeRect(b.x - 3 * px, b.y - 3 * px, b.w + 6 * px, b.h + 6 * px); ctx.restore();
  }
  if (cropDraft) {
    ctx.save();
    ctx.fillStyle = 'rgba(0,0,0,0.5)';
    ctx.beginPath(); ctx.rect(a.x, a.y, a.w, a.h);
    ctx.rect(cropDraft.x + cropDraft.w, cropDraft.y, -cropDraft.w, cropDraft.h);
    ctx.fill('evenodd');
    ctx.strokeStyle = '#ffffff'; ctx.lineWidth = 2 * px; ctx.strokeRect(cropDraft.x, cropDraft.y, cropDraft.w, cropDraft.h);
    ctx.restore();
  }
  el.zoomLabel.textContent = `${Math.round(view.zoom * 100)}%  ·  ${Math.round(a.w)} × ${Math.round(a.h)}`;
  if (ocr.active) layoutTextLayer();
  placeTextEditor();
}

// ---------- history ----------

function snapshot() { return { marks: structuredClone(doc.marks), crop: doc.crop && { ...doc.crop }, revision: nextRevision++ }; }
function commit() {
  ocr.result = null; ocr.qr = []; // the picture changed, so earlier recognition is stale
  history.past.push(snapshot());
  if (history.past.length > HISTORY_LIMIT) history.past.shift();
  history.future = [];
  updateHistoryButtons();
  reportUnsaved();
}
const currentRevision = () => history.past.at(-1)?.revision ?? 0;
/** Tells Snippy whether closing the editor or opening another picture would lose work. */
function reportUnsaved() {
  const unsaved = Boolean(doc.base) && (currentRevision() !== savedRevision || (!el.textEditor.hidden && el.textEditor.value.trim() !== ''));
  if (unsaved === reportedUnsaved) return;
  reportedUnsaved = unsaved;
  invoke('editor_unsaved', { unsaved }).catch(() => {});
}
function restore(state) {
  const sameCrop = JSON.stringify(state.crop) === JSON.stringify(doc.crop);
  revertColorPreview();
  cancelDraft();
  setEmojiPicker(false);
  doc.marks = state.marks; doc.crop = state.crop; selection = null; cropDraft = null; ocr.result = null; ocr.qr = [];
  // Recognised words belong to the picture before the undo; take them off the screen.
  if (ocr.active) void setOcr(false);
  updateOptions();
  // Keep the zoom unless the visible area changed.
  if (sameCrop) render(); else fit();
  reportUnsaved();
}
function undo() { cancelDraft(); if (history.past.length < 2) return; history.future.push(history.past.pop()); restore(structuredClone(history.past.at(-1))); updateHistoryButtons(); }
function redo() { cancelDraft(); const next = history.future.pop(); if (!next) return; history.past.push(next); restore(structuredClone(next)); updateHistoryButtons(); }
function updateHistoryButtons() { el.undo.disabled = history.past.length < 2; el.redo.disabled = history.future.length === 0; }

// ---------- tools and options ----------

function setTool(tool) {
  if (!TOOLS.includes(tool)) return;
  revertColorPreview();
  cancelDraft();
  commitTextEditor();
  setEmojiPicker(false);
  if (prefs.tool === 'crop' && tool !== 'crop') { cropDraft = null; }
  prefs.tool = tool; savePrefs();
  if (tool !== 'select') selection = null;
  if (ocr.active) setOcr(false);
  for (const button of document.querySelectorAll('[data-tool]')) button.setAttribute('aria-checked', String(button.dataset.tool === tool));
  el.stage.dataset.tool = tool;
  updateOptions();
  render();
}

/** The mark the options bar edits: the selected one, while the select tool is in use. */
function selectedMark() {
  return prefs.tool === 'select' && selection !== null ? doc.marks[selection] ?? null : null;
}

/** The highlighter is drawn four times wider than the width setting (at least 12 px). */
const highlighterWidth = (setting) => Math.max(12, setting * 4);

/** The mark the options bar edits: the open text box, or the selected mark in Select mode. */
function activeStyleTarget() {
  if (textAnchor && !el.textEditor.hidden) {
    return {
      type: 'text',
      color: textAnchor.color,
      size: textAnchor.size,
      outline: textAnchor.outline,
      outlineColor: textAnchor.outlineColor,
    };
  }
  return selectedMark();
}

function updateOptions() {
  const mark = activeStyleTarget();
  // With a mark selected (or text open for editing), the bar shows that mark's options and values.
  const tool = mark ? mark.type : prefs.tool;
  const sized = STROKE_TOOLS.has(tool) || tool === 'text' || tool === 'emoji';
  el.colors.hidden = !(STROKE_TOOLS.has(tool) || tool === 'text');
  el.widthOption.hidden = !sized || ocr.active;
  el.outlineOption.hidden = !OUTLINE_TOOLS.has(tool);
  el.fillOption.hidden = !(tool === 'rect' || tool === 'ellipse');
  el.emojiOption.hidden = tool !== 'emoji';
  el.cropOption.hidden = tool !== 'crop';
  el.ocrOption.hidden = !ocr.active;
  for (const node of [el.colors, el.outlineOption, el.fillOption, el.emojiOption, el.cropOption]) if (ocr.active) node.hidden = true;

  const markWidth = !mark ? prefs.width
    : mark.type === 'highlighter' ? mark.setting ?? Math.min(24, Math.max(1, Math.round(mark.width / 4)))
      : mark.width ?? prefs.width;
  const [label, min, max, value] = tool === 'text' ? ['Size', 12, 120, mark?.size ?? prefs.textSize]
    : tool === 'emoji' ? ['Size', 24, 256, mark?.size ?? prefs.emojiSize]
      : ['Width', 1, 24, markWidth];
  el.widthLabel.textContent = label;
  el.widthRange.min = String(min); el.widthRange.max = String(max); el.widthRange.value = String(value);
  el.widthValue.textContent = String(value);
  const outlineOn = mark && 'outline' in mark ? mark.outline : prefs.outline;
  const outlineColor = mark && 'outline' in mark ? (mark.outlineColor ?? null) : prefs.outlineColor;
  const color = mark?.color ?? prefs.color;
  const autoHex = haloFor(color).startsWith('rgba(0,') ? '#1c1c1e' : '#ffffff';
  el.outlineSwitch.checked = outlineOn;
  el.outlineColorSwatch.hidden = !outlineOn;
  el.outlineColorSwatch.classList.toggle('has-custom', Boolean(outlineColor));
  el.outlineColorSwatch.style.setProperty('--outline-auto', autoHex);
  if (outlineColor) {
    el.outlineColorSwatch.style.setProperty('--outline-pick', outlineColor);
  } else {
    el.outlineColorSwatch.style.removeProperty('--outline-pick');
  }
  el.outlineColorSwatch.title = outlineColor
    ? `Outline colour: ${outlineColor} (right-click for auto)`
    : 'Outline colour: auto (click to pick)';
  el.outlineAutoButton.hidden = !(outlineOn && Boolean(outlineColor));
  el.fillSwitch.checked = mark && 'fill' in mark ? mark.fill : prefs.fill;
  for (const swatch of el.colors.querySelectorAll('.swatch[data-color]')) swatch.setAttribute('aria-checked', String(swatch.dataset.color === color));
  const isCustomColor = !COLORS.includes(color);
  if (el.customColorSwatch) {
    el.customColorSwatch.classList.toggle('has-custom', isCustomColor);
    el.customColorSwatch.setAttribute('aria-checked', String(isCustomColor));
    el.customColorSwatch.dataset.contrast = swatchContrast(color);
    el.customColorSwatch.style.setProperty('--active-color', color);
    if (el.activeColorHex) el.activeColorHex.textContent = color.toUpperCase();
    el.customColorSwatch.title = isCustomColor
      ? `Active custom colour: ${color.toUpperCase()} (click to change)`
      : `Active colour: ${color.toUpperCase()} (click for custom RGB)`;
  }
  if (el.customColor && /^#[0-9a-f]{6}$/i.test(color)) el.customColor.value = color;
  if (el.outlineColorInput) {
    el.outlineColorInput.value = outlineColor && /^#[0-9a-f]{6}$/i.test(outlineColor)
      ? outlineColor
      : (haloFor(color).startsWith('rgba(0,') ? '#000000' : '#ffffff');
  }
  el.emojiCurrent.textContent = mark?.type === 'emoji' ? mark.char : prefs.emoji;
}

/** Which size preference the slider changes for the tool (or selected mark) in use. */
function setSizePreference(value) {
  const type = activeStyleTarget()?.type ?? prefs.tool;
  if (type === 'text') prefs.textSize = value;
  else if (type === 'emoji') prefs.emojiSize = value;
  else prefs.width = value;
  savePrefs();
}

function revertColorPreview() {
  if (!colorPreview) return;
  const { index, field = 'color', before } = colorPreview;
  colorPreview = null;
  if (doc.marks[index] && (field === 'outlineColor' ? 'outline' in doc.marks[index] : field in doc.marks[index])) {
    doc.marks[index] = { ...doc.marks[index], [field]: before };
    updateOptions();
    render();
  }
}

function buildPalette() {
  const active = document.createElement('label');
  active.className = 'active-color-pill swatch-custom';
  active.setAttribute('role', 'radio');
  active.setAttribute('aria-label', 'Active colour, click for custom colour');
  el.customColorSwatch = active;

  const hexLabel = document.createElement('span');
  hexLabel.className = 'active-color-hex';
  el.activeColorHex = hexLabel;

  const caret = document.createElement('span');
  caret.className = 'active-color-caret';
  caret.setAttribute('aria-hidden', 'true');

  const input = document.createElement('input'); input.type = 'color';
  el.customColor = input;
  // While the picker is dragged the selected mark only previews; the choice is one undo step.
  input.addEventListener('input', () => {
    for (const swatch of el.colors.querySelectorAll('.swatch[data-color]')) swatch.setAttribute('aria-checked', 'false');
    el.customColorSwatch.style.setProperty('--active-color', input.value);
    el.customColorSwatch.dataset.contrast = swatchContrast(input.value);
    el.activeColorHex.textContent = input.value.toUpperCase();
    el.customColorSwatch.setAttribute('aria-checked', 'true');
    el.customColorSwatch.classList.add('has-custom');
    if (textAnchor && !el.textEditor.hidden) {
      textAnchor.color = input.value;
      placeTextEditor();
      return;
    }
    if (selection !== null && doc.marks[selection] && 'color' in doc.marks[selection]) {
      if (!colorPreview || colorPreview.index !== selection || colorPreview.field !== 'color') {
        revertColorPreview();
        colorPreview = { index: selection, field: 'color', before: doc.marks[selection].color };
      }
      doc.marks[selection] = { ...doc.marks[selection], color: input.value };
      render();
    }
  });
  input.addEventListener('change', () => {
    if (colorPreview && colorPreview.field === 'color' && doc.marks[colorPreview.index]) {
      doc.marks[colorPreview.index] = { ...doc.marks[colorPreview.index], color: colorPreview.before };
    }
    colorPreview = null;
    setColor(input.value);
  });
  input.addEventListener('blur', revertColorPreview);
  active.append(hexLabel, caret, input);
  el.colors.append(active);

  const divider = document.createElement('span');
  divider.className = 'palette-divider';
  divider.setAttribute('aria-hidden', 'true');
  el.colors.append(divider);

  for (const color of COLORS) {
    const swatch = document.createElement('button');
    swatch.type = 'button'; swatch.className = 'swatch'; swatch.dataset.color = color;
    swatch.dataset.contrast = swatchContrast(color);
    swatch.style.background = color; swatch.setAttribute('role', 'radio'); swatch.title = color;
    swatch.addEventListener('click', () => setColor(color));
    el.colors.append(swatch);
  }
}

/** Changing an option also restyles the active text editor or selected mark. */
function setColor(color) { prefs.color = color; savePrefs(); restyleSelection({ color }); updateOptions(); }
function setOutlineColor(outlineColor) {
  prefs.outlineColor = outlineColor;
  savePrefs();
  restyleSelection({ outlineColor });
  updateOptions();
}

function restyleSelection(change) {
  if (textAnchor && !el.textEditor.hidden) {
    if ('color' in change) textAnchor.color = change.color;
    if ('outline' in change) textAnchor.outline = change.outline;
    if ('outlineColor' in change) textAnchor.outlineColor = change.outlineColor;
    if ('size' in change) textAnchor.size = change.size;
    placeTextEditor();
    updateOptions();
    reportUnsaved();
    el.textEditor.focus();
    return;
  }
  if (selection === null) return;
  const mark = doc.marks[selection];
  const patch = {};
  if ('color' in change && 'color' in mark) patch.color = change.color;
  if ('outline' in change && 'outline' in mark) patch.outline = change.outline;
  if ('outlineColor' in change && 'outline' in mark) patch.outlineColor = change.outlineColor;
  if ('fill' in change && 'fill' in mark) patch.fill = change.fill;
  if ('size' in change) {
    if (mark.type === 'text' || mark.type === 'emoji') patch.size = change.size;
    else if (mark.type === 'highlighter') { patch.width = highlighterWidth(change.size); patch.setting = change.size; }
    else if ('width' in mark) patch.width = change.size;
  }
  if ('char' in change && mark.type === 'emoji') patch.char = change.char;
  const changed = Object.keys(patch).some((key) => mark[key] !== patch[key]);
  if (!changed) return;
  doc.marks[selection] = { ...mark, ...patch };
  commit(); updateOptions(); render();
}

function buildEmojiPicker() {
  for (const char of EMOJI) {
    const button = document.createElement('button');
    button.type = 'button'; button.textContent = char; button.title = char;
    button.addEventListener('click', () => chooseEmoji(char));
    el.emojiGrid.append(button);
  }
  el.emojiButton.addEventListener('click', () => {
    const opening = el.emojiPicker.hidden;
    setEmojiPicker(opening);
    if (opening) {
      const rect = el.emojiButton.getBoundingClientRect();
      const pickerRect = el.emojiPicker.getBoundingClientRect();
      const left = Math.min(Math.max(8, rect.left), Math.max(8, window.innerWidth - pickerRect.width - 8));
      const top = Math.min(Math.max(8, rect.bottom + 6), Math.max(8, window.innerHeight - pickerRect.height - 8));
      el.emojiPicker.style.left = `${Math.round(left)}px`;
      el.emojiPicker.style.top = `${Math.round(top)}px`;
    }
  });
  el.emojiPicker.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && !event.isComposing) { event.stopPropagation(); setEmojiPicker(false); el.emojiButton.focus(); }
  });
  // Win + . inserts system emoji through TSF composition (`isComposing: true` on `input`, then
  // `compositionend` without a trailing `input`). Accept only actual emoji graphemes so stray
  // letters or digits can never become the stamp.
  const applyEmojiInput = () => {
    const found = lastEmoji(el.emojiInput.value);
    if (found) {
      chooseEmoji(found);
    } else if (el.emojiInput.value) {
      el.emojiInput.value = '';
    }
  };
  el.emojiInput.addEventListener('input', (event) => {
    if (event.isComposing) return;
    applyEmojiInput();
  });
  el.emojiInput.addEventListener('compositionend', () => {
    queueMicrotask(applyEmojiInput);
  });
  el.emojiInput.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && !event.isComposing) {
      event.preventDefault();
      applyEmojiInput();
    }
  });
  document.addEventListener('pointerdown', (event) => {
    if (!el.emojiPicker.hidden && !el.emojiPicker.contains(event.target) && !el.emojiButton.contains(event.target)) setEmojiPicker(false);
  });
}

function setEmojiPicker(open) {
  el.emojiPicker.hidden = !open;
  el.emojiButton.setAttribute('aria-expanded', String(open));
  if (open) {
    el.emojiInput.value = '';
    el.emojiGrid.querySelector('button')?.focus();
  } else {
    el.emojiInput.value = '';
  }
}

function chooseEmoji(char) {
  const valid = lastEmoji(char);
  if (!valid) return;
  prefs.emoji = valid; savePrefs();
  setEmojiPicker(false); el.emojiInput.value = '';
  // A selected stamp changes in place; otherwise the next click stamps the new emoji.
  if (selectedMark()?.type === 'emoji') { restyleSelection({ char: valid }); return; }
  updateOptions();
  setTool('emoji');
}

// ---------- pointer input ----------

function newMark(tool, p) {
  const base = { color: prefs.color, width: prefs.width, outline: prefs.outline, outlineColor: prefs.outlineColor };
  switch (tool) {
    case 'pen': return { type: 'pen', points: [[p.x, p.y]], ...base };
    case 'highlighter': return { type: 'highlighter', points: [[p.x, p.y]], color: prefs.color, width: highlighterWidth(prefs.width), setting: prefs.width, outline: false };
    case 'arrow': case 'line': return { type: tool, x1: p.x, y1: p.y, x2: p.x, y2: p.y, ...base };
    case 'rect': case 'ellipse': return { type: tool, x: p.x, y: p.y, w: 0, h: 0, fill: prefs.fill, ...base };
    case 'blur': return { type: 'blur', x: p.x, y: p.y, w: 0, h: 0 };
    default: return null;
  }
}

let activePointer = null; // the one pointer a gesture follows; others are ignored meanwhile
let lastPointer = null; // last pointer position in image coords over the canvas
let quickMoveModifier = false; // Alt or Ctrl held: drag any existing mark without switching tools

function updateMoveCursor() {
  if (draft?.kind === 'move') {
    el.stage.dataset.moveCursor = 'grabbing';
    return;
  }
  const canGrab = Boolean(doc.base) && !ocr.active && prefs.tool !== 'crop'
    && (quickMoveModifier || prefs.tool === 'select');
  if (canGrab && lastPointer && hit(lastPointer) !== null) {
    el.stage.dataset.moveCursor = 'grab';
  } else {
    delete el.stage.dataset.moveCursor;
  }
}

el.canvas.addEventListener('pointerdown', (event) => {
  if (event.button !== 0 || !doc.base || ocr.active) return;
  if (activePointer !== null && activePointer !== event.pointerId) return;
  const p = toImage(event);
  lastPointer = p;
  quickMoveModifier = event.altKey || event.ctrlKey;
  const tool = prefs.tool;
  // Hold Alt or Ctrl in any drawing/text/emoji/blur tool to grab and move any placed mark.
  if (quickMoveModifier && tool !== 'crop') {
    commitTextEditor();
    const index = hit(p);
    event.preventDefault();
    if (index !== null) {
      revertColorPreview();
      selection = index;
      el.canvas.setPointerCapture(event.pointerId);
      activePointer = event.pointerId;
      draft = { kind: 'move', start: p, original: doc.marks[index], moved: false, quickMove: tool !== 'select' };
      updateMoveCursor();
      render();
    }
    return;
  }
  if (tool === 'text') {
    const existingIndex = hit(p);
    if (existingIndex !== null && doc.marks[existingIndex].type === 'text') {
      const mark = doc.marks.splice(existingIndex, 1)[0];
      selection = null; updateOptions(); render();
      openTextEditor({ x: mark.x, y: mark.y }, mark, existingIndex);
    } else {
      openTextEditor(p);
    }
    event.preventDefault();
    return;
  }
  commitTextEditor();
  if (tool === 'emoji') {
    doc.marks.push({ type: 'emoji', x: p.x, y: p.y, char: prefs.emoji, size: prefs.emojiSize });
    commit(); render(); return;
  }
  if (tool === 'select') {
    revertColorPreview();
    selection = hit(p);
    if (selection !== null) {
      el.canvas.setPointerCapture(event.pointerId);
      activePointer = event.pointerId;
      draft = { kind: 'move', start: p, original: doc.marks[selection], moved: false, quickMove: false };
    } else {
      draft = null;
    }
    updateOptions(); updateMoveCursor(); render(); return;
  }
  el.canvas.setPointerCapture(event.pointerId);
  activePointer = event.pointerId;
  if (tool === 'crop') { draft = { kind: 'crop', start: p }; cropDraft = { x: p.x, y: p.y, w: 0, h: 0 }; render(); return; }
  draft = { kind: 'draw', start: p, mark: newMark(tool, p) };
});

el.canvas.addEventListener('pointermove', (event) => {
  if (!doc.base) return;
  lastPointer = toImage(event);
  quickMoveModifier = event.altKey || event.ctrlKey;
  if (!draft || event.pointerId !== activePointer) {
    updateMoveCursor();
    return;
  }
  updateDraft(event);
  render();
});

el.canvas.addEventListener('pointerleave', () => {
  lastPointer = null;
  if (!draft) updateMoveCursor();
});

/** Moves the gesture in progress to the pointer's position. */
function updateDraft(event) {
  const p = toImage(event);
  if (draft.kind === 'move') {
    const dx = p.x - draft.start.x; const dy = p.y - draft.start.y;
    doc.marks[selection] = moveMark(draft.original, dx, dy);
    if (dx !== 0 || dy !== 0) draft.moved = true; // a plain click selects without a history step
  } else if (draft.kind === 'crop') {
    // Only what the editor shows can be kept: a crop of a cropped picture stays inside it.
    // Both corners are rounded to whole pixels inside the area first, so the crop can never take
    // a column or row the previous crop left out.
    const a = area();
    const clamp = (value, low, high) => Math.min(Math.max(Math.round(value), low), high);
    const [sx, sy] = [clamp(draft.start.x, a.x, a.x + a.w), clamp(draft.start.y, a.y, a.y + a.h)];
    cropDraft = normalizeRect(sx, sy, clamp(p.x, a.x, a.x + a.w), clamp(p.y, a.y, a.y + a.h));
  } else {
    const mark = draft.mark;
    if (mark.points) mark.points.push([p.x, p.y]);
    else if ('x1' in mark) {
      mark.x2 = p.x; mark.y2 = p.y;
      if (event.shiftKey) { // snap to 45°
        const angle = Math.round(Math.atan2(p.y - mark.y1, p.x - mark.x1) / (Math.PI / 4)) * (Math.PI / 4);
        const length = Math.hypot(p.x - mark.x1, p.y - mark.y1);
        mark.x2 = mark.x1 + length * Math.cos(angle); mark.y2 = mark.y1 + length * Math.sin(angle);
      }
    } else {
      let w = p.x - draft.start.x; let h = p.y - draft.start.y;
      if (event.shiftKey) { const s = Math.max(Math.abs(w), Math.abs(h)); w = Math.sign(w || 1) * s; h = Math.sign(h || 1) * s; }
      Object.assign(mark, normalizeRect(draft.start.x, draft.start.y, draft.start.x + w, draft.start.y + h));
    }
  }
}

/** A mark too small to mean anything: a click with a line, arrow, shape or pixelate tool. */
function tooSmall(mark) {
  if (mark.points) return false; // a pen or highlighter dot is intended
  if ('x1' in mark) return Math.hypot(mark.x2 - mark.x1, mark.y2 - mark.y1) < 3;
  return mark.w < 3 || mark.h < 3;
}

function finishPointer(event) {
  if (event.pointerId !== activePointer) return;
  activePointer = null;
  if (!draft) return;
  updateDraft(event); // the release point counts, not only the last move
  const finished = draft;
  draft = null;
  if (finished.kind === 'move') {
    if (finished.moved) commit();
    if (finished.quickMove) selection = null;
  } else if (finished.kind === 'draw') {
    const mark = finished.mark;
    if (!tooSmall(mark)) { doc.marks.push(mark); commit(); }
  }
  updateMoveCursor();
  render();
}

/** Drops the gesture in progress: a move puts the mark back; nothing reaches the history. */
function cancelDraft() {
  if (draft?.kind === 'move' && selection !== null && doc.marks[selection]) {
    doc.marks[selection] = draft.original;
    if (draft.quickMove) selection = null;
  }
  if (draft?.kind === 'crop') cropDraft = null;
  if (activePointer !== null && el.canvas.hasPointerCapture(activePointer)) el.canvas.releasePointerCapture(activePointer);
  activePointer = null;
  draft = null;
  updateMoveCursor();
}
el.canvas.addEventListener('pointerup', finishPointer);
el.canvas.addEventListener('pointercancel', (event) => {
  if (event.pointerId !== activePointer) return;
  cancelDraft(); render();
});
el.canvas.addEventListener('lostpointercapture', (event) => {
  if (event.pointerId !== activePointer) return;
  if (draft) { cancelDraft(); render(); }
  else activePointer = null;
});
el.canvas.addEventListener('dblclick', (event) => {
  // Only the select and text tools reopen text: with a drawing tool the clicks drew something.
  if (ocr.active || (prefs.tool !== 'select' && prefs.tool !== 'text')) return;
  const index = hit(toImage(event));
  if (index !== null && doc.marks[index].type === 'text') {
    const mark = doc.marks.splice(index, 1)[0];
    selection = null; updateOptions(); render();
    openTextEditor({ x: mark.x, y: mark.y }, mark, index);
  }
});

// ---------- text ----------

let textAnchor = null;
let interactingOptionsBar = false;
/** `index` is where an edited text mark came from, so it goes back to the same layer. */
function openTextEditor(p, existing = null, index = null) {
  commitTextEditor();
  textAnchor = {
    x: p.x,
    y: p.y,
    existing,
    index,
    color: existing?.color ?? prefs.color,
    size: existing?.size ?? prefs.textSize,
    outline: existing?.outline ?? prefs.outline,
    outlineColor: existing ? (existing.outlineColor ?? null) : prefs.outlineColor,
  };
  el.textEditor.value = existing?.text ?? '';
  el.textEditor.hidden = false;
  updateOptions();
  placeTextEditor();
  el.textEditor.focus();
}
/** Keeps the text box over its anchor, at the text's size, and with its live outline preview. */
function placeTextEditor() {
  if (el.textEditor.hidden || !textAnchor) return;
  const a = area();
  const size = textAnchor.size;
  const strokePx = textStrokeWidth(size) * view.zoom;
  const pad = textAnchor.outline ? Math.ceil(strokePx / 2) + 1 : 0;
  Object.assign(el.textEditor.style, {
    left: `${(textAnchor.x - a.x) * view.zoom - pad - 1}px`,
    top: `${(textAnchor.y - a.y) * view.zoom - pad - 1}px`,
    padding: `${pad}px`,
    fontSize: `${size * view.zoom}px`,
  });
  applyTextInputStyle(el.textEditor, {
    color: textAnchor.color,
    outline: textAnchor.outline,
    outlineColor: textAnchor.outlineColor,
    strokePx,
  });
  autosizeText();
}
function autosizeText() {
  const pad = parseFloat(el.textEditor.style.paddingLeft) || 0;
  el.textEditor.style.width = '0px'; el.textEditor.style.height = '0px';
  el.textEditor.style.width = `${Math.max(40, el.textEditor.scrollWidth - pad * 2 + 8)}px`;
  el.textEditor.style.height = `${Math.max(20, el.textEditor.scrollHeight - pad * 2)}px`;
}
function commitTextEditor() {
  if (el.textEditor.hidden || !textAnchor) return;
  const text = el.textEditor.value.replace(/\s+$/, '');
  const { x, y, existing, index, color, size, outline, outlineColor } = textAnchor;
  textAnchor = null; // first, so the blur that hiding the box causes does not commit twice
  el.textEditor.hidden = true;
  if (text) {
    const mark = existing
      ? { ...existing, text, color, size, outline, outlineColor }
      : { type: 'text', x, y, text, color, size, outline, outlineColor };
    doc.marks.splice(index ?? doc.marks.length, 0, mark);
  }
  const changed = existing
    ? text !== existing.text
      || color !== existing.color
      || size !== existing.size
      || outline !== existing.outline
      || (outlineColor ?? null) !== (existing.outlineColor ?? null)
    : Boolean(text);
  // Unchanged text needs no history entry; edited style/text or removed text does.
  if (changed) commit();
  updateOptions();
  reportUnsaved();
  render();
}
el.textEditor.addEventListener('input', () => { autosizeText(); reportUnsaved(); });
el.textEditor.addEventListener('keydown', (event) => {
  // An input method (Chinese, Japanese…) uses Enter and Escape for its own candidates.
  if (event.isComposing || event.keyCode === 229) return;
  // Saving and copying still work while typing (layout-independent via event.code).
  if (event.ctrlKey && !event.altKey && !event.metaKey && event.code === 'KeyS') {
    event.preventDefault(); commitTextEditor(); void exportImage(event.shiftKey ? 'save-as' : 'save'); return;
  }
  event.stopPropagation();
  if (event.key === 'Escape') {
    if (textAnchor?.existing) {
      el.textEditor.value = textAnchor.existing.text;
      textAnchor.color = textAnchor.existing.color;
      textAnchor.size = textAnchor.existing.size;
      textAnchor.outline = textAnchor.existing.outline;
      textAnchor.outlineColor = textAnchor.existing.outlineColor ?? null;
    } else {
      el.textEditor.value = '';
    }
    commitTextEditor();
  }
  if (event.key === 'Enter' && !event.shiftKey) { event.preventDefault(); commitTextEditor(); }
});
el.textEditor.addEventListener('blur', (event) => {
  // Interacting with Colour / Size / Outline in the options bar restyles the open text box
  // in place instead of committing and discarding the user's change.
  if (interactingOptionsBar || (event.relatedTarget instanceof Node && el.optionsBar.contains(event.relatedTarget))) {
    return;
  }
  commitTextEditor();
});

// ---------- crop ----------

function applyCrop() {
  if (!cropDraft || cropDraft.w < 4 || cropDraft.h < 4) { setStatus('Drag over the image to choose the area to keep.'); return; }
  doc.crop = { x: cropDraft.x, y: cropDraft.y, w: cropDraft.w, h: cropDraft.h }; // already whole pixels inside the area
  cropDraft = null; commit(); fit(); setTool('select');
}
function resetCrop() { cropDraft = null; if (doc.crop) { doc.crop = null; commit(); } fit(); }

// ---------- text recognition ----------

async function loadLanguages() {
  try {
    const languages = await invoke('ocr_languages');
    el.ocrLanguage.replaceChildren(new Option('Auto', ''));
    for (const language of languages) el.ocrLanguage.append(new Option(language.name || language.tag, language.tag));
    el.ocrLanguage.value = languages.some((l) => l.tag === prefs.ocrLanguage) ? prefs.ocrLanguage : '';
    if (!languages.length) el.textButton.title = 'Windows has no text recognition language installed';
  } catch (error) {
    el.textButton.disabled = true;
    el.textButton.title = errorText(error);
  }
}

async function setOcr(active) {
  setEmojiPicker(false);
  ocr.active = active;
  el.textButton.setAttribute('aria-pressed', String(active));
  el.textLayer.hidden = !active;
  updateOptions();
  const request = ++ocrRequest; // any earlier request's answer is now stale
  if (!active) { el.textLayer.replaceChildren(); window.getSelection()?.removeAllRanges(); return; }
  cancelDraft(); commitTextEditor(); selection = null; render();
  const language = el.ocrLanguage.value;
  if (ocr.result && ocr.language === language) { layoutTextLayer(); updateQrActions(); return; }
  el.ocrStatus.textContent = 'Reading text…';
  $('copyTextButton').disabled = true;
  el.copyQrButton.hidden = true;
  el.openQrLinkButton.hidden = true;
  try {
    // Read what the editor shows, marks and crop included, like the picture that would be saved.
    const a = area();
    const png = await flatten();
    // Text and QR codes are read side by side; a picture may hold either or both.
    const [result, codes] = await Promise.all([
      invoke('editor_ocr', png, { headers: { 'snippy-language': language } }),
      invoke('editor_qr', png).catch(() => []),
    ]);
    // Turned off, asked again (another language) or another picture loaded meanwhile: drop it.
    if (!ocr.active || request !== ocrRequest) return;
    ocr.result = result;
    ocr.qr = codes;
    ocr.origin = { x: a.x, y: a.y };
    ocr.language = language;
    const words = ocr.result.lines.reduce((sum, line) => sum + line.words.length, 0);
    const lines = ocr.result.lines.length;
    const parts = [];
    if (codes.length) parts.push(codes.length === 1 ? `QR code: ${codes[0]}` : `${codes.length} QR codes`);
    if (words) parts.push(`${lines} ${lines === 1 ? 'line' : 'lines'} · select words with the mouse, then Ctrl+C`);
    el.ocrStatus.textContent = parts.length ? parts.join(' · ') : 'No text or QR code found';
    el.ocrStatus.title = codes.join('\n');
    layoutTextLayer();
    updateQrActions();
    $('copyTextButton').disabled = !words && !codes.length;
  } catch (error) {
    if (request !== ocrRequest) return;
    el.ocrStatus.textContent = '';
    el.copyQrButton.hidden = true;
    el.openQrLinkButton.hidden = true;
    setStatus(errorText(error), true);
  }
}

/** First clean http(s) URL among decoded QR codes, if any. */
function firstQrUrl(codes) {
  for (const raw of codes) {
    const trimmed = String(raw).trim();
    if (!/^https?:\/\//i.test(trimmed) || /[\s\u0000-\u001f\u007f]/.test(trimmed)) continue;
    try {
      const parsed = new URL(trimmed);
      if ((parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname && !parsed.username && !parsed.password) {
        return trimmed;
      }
    } catch { /* not a valid URL */ }
  }
  return null;
}

function updateQrActions() {
  const codes = ocr.qr ?? [];
  el.copyQrButton.hidden = codes.length === 0;
  el.copyQrButton.textContent = codes.length === 1 ? 'Copy QR' : `Copy ${codes.length} QR codes`;
  el.copyQrButton.title = codes.join('\n');
  const link = firstQrUrl(codes);
  el.openQrLinkButton.hidden = !link;
  el.openQrLinkButton.dataset.url = link ?? '';
  el.openQrLinkButton.title = link ? `Open ${link}` : '';
}

async function copyQrCodes() {
  const codes = ocr.qr ?? [];
  if (!codes.length) return;
  try {
    await navigator.clipboard.writeText(codes.join('\n'));
    setStatus(codes.length === 1 ? 'QR code copied' : `${codes.length} QR codes copied`);
  } catch (error) {
    setStatus(errorText(error), true);
  }
}

async function openQrLink() {
  const url = el.openQrLinkButton.dataset.url;
  if (!url) return;
  try {
    await invoke('open_qr_url', { url });
    setStatus(`Opened ${url}`);
  } catch (error) {
    setStatus(errorText(error), true);
  }
}

/** Places recognised words as transparent, selectable text over the picture. */
function layoutTextLayer() {
  if (!ocr.result) return;
  const a = area();
  const z = view.zoom;
  const fragment = document.createDocumentFragment();
  ocr.result.lines.forEach((line, lineIndex) => {
    line.words.forEach((word, wordIndex) => {
      const span = document.createElement('span');
      span.className = 'ocr-word';
      span.textContent = word.text + (wordIndex < line.words.length - 1 ? ' ' : '');
      const o = ocr.origin ?? { x: 0, y: 0 };
      Object.assign(span.style, { left: `${(word.x + o.x - a.x) * z}px`, top: `${(word.y + o.y - a.y) * z}px`, height: `${word.height * z}px`, fontSize: `${word.height * z}px` });
      span.dataset.width = String(word.width * z);
      fragment.append(span);
    });
    if (lineIndex < ocr.result.lines.length - 1) fragment.append(document.createTextNode('\n'));
  });
  el.textLayer.replaceChildren(fragment);
  // Batch layout reads before style writes so zooming triggers 1 reflow instead of N.
  const spans = [...el.textLayer.querySelectorAll('.ocr-word')];
  const widths = spans.map((span) => span.getBoundingClientRect().width || 1);
  for (let i = 0; i < spans.length; i += 1) {
    spans[i].style.transform = `scaleX(${Number(spans[i].dataset.width) / widths[i]})`;
  }
}

async function copyAllText() {
  if (!ocr.result) return;
  // QR codes first (their contents), then the recognised text.
  const text = [...(ocr.qr ?? []), ...ocr.result.lines.map((line) => line.text)].join('\n');
  try { await navigator.clipboard.writeText(text); setStatus('Text copied'); } catch (error) { setStatus(errorText(error), true); }
}

// ---------- export ----------

async function flatten() {
  const a = area();
  const out = document.createElement('canvas');
  out.width = a.w; out.height = a.h;
  const o = out.getContext('2d');
  o.translate(-a.x, -a.y);
  o.drawImage(doc.base, 0, 0);
  doc.marks.forEach((mark) => drawMark(o, mark));
  const blob = await new Promise((resolve) => out.toBlob(resolve, 'image/png'));
  // The browser gives no picture back when the canvas is too large for it.
  if (!blob) throw new Error('The picture is too large to export');
  return new Uint8Array(await blob.arrayBuffer());
}

async function exportImage(action) {
  commitTextEditor();
  if (!doc.base || exportingDocumentId === doc.id) return;
  // What is being exported, fixed now: edits or another picture may follow while it encodes.
  const revision = currentRevision();
  const documentId = doc.id;
  exportingDocumentId = documentId;
  try {
    setStatus(action === 'copy' ? 'Copying…' : 'Saving…');
    const png = await flatten();
    const path = await invoke('editor_export', png, {
      headers: { 'snippy-action': action, 'snippy-document': String(documentId) },
    });
    if (doc.id !== documentId) return; // another picture is open now; this result is not its
    if (action === 'copy') setStatus('Image copied to the clipboard');
    else setStatus(path ? `Saved ${path}` : 'Not saved');
    // Copied or saved, this state of the picture is safe to close without asking.
    if (action === 'copy' || path) { savedRevision = revision; reportUnsaved(); }
  } catch (error) {
    if (doc.id === documentId) setStatus(errorText(error), true);
  } finally {
    if (exportingDocumentId === documentId) exportingDocumentId = null;
  }
}

// ---------- zoom ----------

function fit() {
  const a = area();
  const box = el.stage.getBoundingClientRect();
  view.zoom = Math.min(1, (box.width - 48) / a.w, (box.height - 48) / a.h);
  view.zoom = Math.min(maxZoom(), Math.max(0.01, view.zoom)); // a very wide picture still fits
  view.fit = true;
  render();
}
/** Canvas limits in Chromium: 32767 px a side and 2^28 pixels in all; stay below both. */
const CANVAS_SIDE_LIMIT = 16384;
const CANVAS_AREA_LIMIT = 2 ** 27;
function maxZoom() {
  const a = area();
  const dpr = window.devicePixelRatio || 1;
  const bySide = CANVAS_SIDE_LIMIT / (Math.max(a.w, a.h) * dpr);
  const byArea = Math.sqrt(CANVAS_AREA_LIMIT / (a.w * a.h)) / dpr;
  return Math.max(MIN_ZOOM, Math.min(MAX_ZOOM, bySide, byArea));
}
function zoomBy(factor) { view.zoom = Math.min(maxZoom(), Math.max(MIN_ZOOM, view.zoom * factor)); view.fit = false; render(); }

el.stage.addEventListener('wheel', (event) => {
  if (!event.ctrlKey) return;
  event.preventDefault();
  zoomBy(event.deltaY < 0 ? 1.15 : 1 / 1.15);
}, { passive: false });
window.addEventListener('resize', () => { if (view.fit) fit(); });

// ---------- keyboard ----------

// Prevent the browser context menu (Reload would silently wipe unsaved edits), while keeping
// native copy/paste inside text inputs.
document.addEventListener('contextmenu', (event) => {
  const target = event.target;
  if (target === el.textEditor || target === el.emojiInput) return;
  event.preventDefault();
}, true);

const TYPING_INPUTS = new Set(['text', 'search', 'email', 'url', 'number', 'password']);
document.addEventListener('keyup', (event) => {
  quickMoveModifier = event.altKey || event.ctrlKey;
  if (event.key === 'Alt' && !(event.target instanceof HTMLTextAreaElement || event.target instanceof HTMLInputElement)) {
    event.preventDefault();
  }
  updateMoveCursor();
});
window.addEventListener('blur', () => {
  quickMoveModifier = false;
  updateMoveCursor();
});
document.addEventListener('keydown', (event) => {
  const target = event.target;
  quickMoveModifier = event.altKey || event.ctrlKey;
  updateMoveCursor();
  if ((target instanceof HTMLInputElement && TYPING_INPUTS.has(target.type)) || target instanceof HTMLSelectElement || target instanceof HTMLTextAreaElement || event.isComposing) return;
  if (event.key === 'Alt') { event.preventDefault(); return; }
  const code = event.code;
  const key = event.key.toLowerCase();
  const ctrlOnly = event.ctrlKey && !event.altKey && !event.metaKey;
  if (ctrlOnly && code === 'KeyZ') { event.preventDefault(); event.shiftKey ? redo() : undo(); return; }
  if (ctrlOnly && code === 'KeyY') { event.preventDefault(); redo(); return; }
  if (ctrlOnly && code === 'KeyS') { event.preventDefault(); void exportImage(event.shiftKey ? 'save-as' : 'save'); return; }
  if (ctrlOnly && code === 'KeyC') {
    if (ocr.active && String(window.getSelection())) return; // native copy of the selected words
    event.preventDefault(); void exportImage('copy'); return;
  }
  if (ctrlOnly && code === 'KeyA' && ocr.active) { event.preventDefault(); window.getSelection()?.selectAllChildren(el.textLayer); return; }
  if (ctrlOnly && (code === 'Equal' || code === 'NumpadAdd' || key === '=' || key === '+')) { event.preventDefault(); zoomBy(1.25); return; }
  if (ctrlOnly && (code === 'Minus' || code === 'NumpadSubtract' || key === '-')) { event.preventDefault(); zoomBy(0.8); return; }
  if (ctrlOnly && (code === 'Digit0' || code === 'Numpad0' || key === '0')) { event.preventDefault(); fit(); return; }
  if (event.ctrlKey || event.altKey || event.metaKey) return;
  if ((key === 'delete' || key === 'backspace') && selection !== null) { revertColorPreview(); cancelDraft(); doc.marks.splice(selection, 1); selection = null; commit(); updateOptions(); render(); return; }
  // 1 px nudge with Arrow keys (10 px with Shift) when a mark is selected.
  if (selection !== null && doc.marks[selection] && (key === 'arrowleft' || key === 'arrowright' || key === 'arrowup' || key === 'arrowdown')) {
    event.preventDefault();
    const step = event.shiftKey ? 10 : 1;
    const dx = key === 'arrowleft' ? -step : key === 'arrowright' ? step : 0;
    const dy = key === 'arrowup' ? -step : key === 'arrowdown' ? step : 0;
    doc.marks[selection] = moveMark(doc.marks[selection], dx, dy);
    commit(); render(); return;
  }
  // Enter on a focused button presses that button; on the picture it applies the crop.
  if (key === 'enter' && prefs.tool === 'crop' && !(target instanceof HTMLButtonElement)) { applyCrop(); return; }
  if (key === 'escape') {
    if (!el.emojiPicker.hidden) { setEmojiPicker(false); return; }
    if (ocr.active) { void setOcr(false); return; }
    revertColorPreview(); cancelDraft(); selection = null; cropDraft = null; updateOptions(); render(); return;
  }
  if (code === 'KeyO') { if (!el.textButton.disabled) void setOcr(!ocr.active); return; }
  if (TOOL_CODES[code] && !(target instanceof HTMLInputElement && target.type === 'color')) setTool(TOOL_CODES[code]);
});
// Moving between monitors changes the pixel ratio: redraw sharp at the same zoom.
matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`).addEventListener?.('change', function onRatio() {
  render();
  matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`).addEventListener('change', onRatio, { once: true });
}, { once: true });

// ---------- wiring ----------

function bind() {
  for (const button of document.querySelectorAll('[data-tool]')) button.addEventListener('click', () => setTool(button.dataset.tool));
  el.undo.addEventListener('click', undo);
  el.redo.addEventListener('click', redo);
  el.textButton.addEventListener('click', () => void setOcr(!ocr.active));
  el.ocrLanguage.addEventListener('change', () => { prefs.ocrLanguage = el.ocrLanguage.value; savePrefs(); ocr.result = null; void setOcr(true); });
  $('copyTextButton').addEventListener('click', copyAllText);
  el.copyQrButton.addEventListener('click', () => void copyQrCodes());
  el.openQrLinkButton.addEventListener('click', () => void openQrLink());
  $('copyButton').addEventListener('click', () => void exportImage('copy'));
  $('saveButton').addEventListener('click', () => void exportImage('save'));
  $('saveAsButton').addEventListener('click', () => void exportImage('save-as'));
  $('applyCropButton').addEventListener('click', applyCrop);
  $('resetCropButton').addEventListener('click', resetCrop);
  el.optionsBar.addEventListener('pointerdown', (event) => {
    if (!textAnchor || el.textEditor.hidden) return;
    if (event.target instanceof Element && event.target.closest('#colorOptions, #widthOption, #outlineOption')) {
      interactingOptionsBar = true;
      window.addEventListener('pointerup', () => { interactingOptionsBar = false; }, { once: true });
      window.addEventListener('pointercancel', () => { interactingOptionsBar = false; }, { once: true });
    }
  });
  el.widthRange.addEventListener('input', () => {
    const value = Number(el.widthRange.value);
    setSizePreference(value);
    el.widthValue.textContent = String(value);
    if (textAnchor && !el.textEditor.hidden) {
      textAnchor.size = value;
      placeTextEditor();
      reportUnsaved();
    }
  });
  el.widthRange.addEventListener('change', () => restyleSelection({ size: Number(el.widthRange.value) }));
  el.outlineSwitch.addEventListener('change', () => {
    prefs.outline = el.outlineSwitch.checked;
    savePrefs();
    restyleSelection({ outline: prefs.outline });
    updateOptions();
  });
  el.outlineColorInput.addEventListener('input', () => {
    el.outlineColorSwatch.style.setProperty('--outline-pick', el.outlineColorInput.value);
    el.outlineColorSwatch.classList.add('has-custom');
    el.outlineAutoButton.hidden = false;
    if (textAnchor && !el.textEditor.hidden) {
      textAnchor.outlineColor = el.outlineColorInput.value;
      placeTextEditor();
      updateOptions();
      return;
    }
    if (selection !== null && doc.marks[selection] && 'outline' in doc.marks[selection]) {
      if (!colorPreview || colorPreview.index !== selection || colorPreview.field !== 'outlineColor') {
        revertColorPreview();
        colorPreview = { index: selection, field: 'outlineColor', before: doc.marks[selection].outlineColor ?? null };
      }
      doc.marks[selection] = { ...doc.marks[selection], outlineColor: el.outlineColorInput.value };
      render();
    }
  });
  el.outlineColorInput.addEventListener('change', () => {
    if (colorPreview && colorPreview.field === 'outlineColor' && doc.marks[colorPreview.index]) {
      doc.marks[colorPreview.index] = { ...doc.marks[colorPreview.index], outlineColor: colorPreview.before };
    }
    colorPreview = null;
    setOutlineColor(el.outlineColorInput.value);
  });
  el.outlineColorInput.addEventListener('blur', revertColorPreview);
  el.outlineColorSwatch.addEventListener('contextmenu', (event) => {
    event.preventDefault();
    event.stopPropagation();
    setOutlineColor(null);
  });
  el.outlineAutoButton.addEventListener('click', () => setOutlineColor(null));
  el.fillSwitch.addEventListener('change', () => { prefs.fill = el.fillSwitch.checked; savePrefs(); restyleSelection({ fill: prefs.fill }); });
}

async function load() {
  const generation = ++loadGeneration;
  try {
    const info = await invoke('editor_info');
    if (generation !== loadGeneration) return;
    // Prefer the zero-copy WebView2 SharedBuffer posted by `editor_info`; fall back to IPC.
    const sharedBuffer = await takeSharedEditorFrame(info.id);
    if (generation !== loadGeneration) {
      if (sharedBuffer) releaseSharedBuffer(sharedBuffer);
      return;
    }
    const buffer = sharedBuffer ?? await invoke('editor_pixels', { document: info.id });
    if (generation !== loadGeneration) {
      if (sharedBuffer) releaseSharedBuffer(sharedBuffer);
      return;
    }
    const pixels = new Uint8ClampedArray(buffer);
    if (pixels.length !== info.width * info.height * 4) {
      if (sharedBuffer) releaseSharedBuffer(sharedBuffer);
      throw new Error('The image data is incomplete');
    }
    const image = new ImageData(pixels, info.width, info.height);
    doc.base = document.createElement('canvas');
    doc.base.width = info.width; doc.base.height = info.height;
    doc.base.getContext('2d').putImageData(image, 0, 0);
    if (sharedBuffer) releaseSharedBuffer(sharedBuffer);
    // A text box still open belongs to the previous picture: close it without keeping its text.
    colorPreview = null;
    textAnchor = null; el.textEditor.hidden = true; cancelDraft(); setEmojiPicker(false);
    Object.assign(doc, { id: info.id, width: info.width, height: info.height, name: info.name, marks: [], crop: null });
    history.past = [snapshot()]; history.future = []; updateHistoryButtons();
    savedRevision = currentRevision(); reportedUnsaved = true; reportUnsaved();
    ocrRequest += 1;
    selection = null; cropDraft = null; ocr = { active: false, result: null, qr: [], language: null };
    el.textLayer.hidden = true; el.textLayer.replaceChildren(); el.textButton.setAttribute('aria-pressed', 'false');
    el.ocrStatus.textContent = '';
    updateQrActions();
    updateOptions();
    document.title = 'Snippy | Editor';
    setStatus(info.path ?? 'Unsaved snip — Save stores it in your screenshots folder.');
    fit();
  } catch (error) {
    if (generation !== loadGeneration) return;
    setStatus(errorText(error), true);
  }
}

async function start() {
  if (typeof invoke !== 'function') { setStatus('Open the editor from Snippy.', true); return; }
  buildPalette(); buildEmojiPicker(); bind();
  setTool(prefs.tool);
  void loadLanguages();
  await listen('editor-load', () => { void load(); });
  try {
    await load();
  } finally {
    // Shown even if `load()` failed, so the window never stays invisible with an unseen error.
    await invoke('editor_ready').catch(() => {});
  }
}

start().catch((error) => setStatus(errorText(error), true));
