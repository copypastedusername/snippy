'use strict';

// "Draw before you keep it": with Draw on, a rectangle selection stays open after the drag and
// can be marked up (pen, marker, arrow, box, text, pixelate) before Enter keeps it. The marks are
// drawn with marks.js, the same code the editor uses, and flattened onto the selection's pixels.

const OverlayDraw = (() => {
  const STORAGE_KEY = 'snippy-overlay-draw';
  const COLOURS = ['#ff3b30', '#ffcc00', '#34c759', '#0a84ff', '#ffffff', '#1c1c1e'];
  const TOOLS = [
    // The editor's keys, so a tool has the same key everywhere.
    { id: 'pen', label: 'Pen', key: 'P', code: 'KeyP' },
    { id: 'highlighter', label: 'Marker', key: 'H', code: 'KeyH' },
    { id: 'arrow', label: 'Arrow', key: 'A', code: 'KeyA' },
    { id: 'rect', label: 'Box', key: 'R', code: 'KeyR' },
    { id: 'text', label: 'Text', key: 'T', code: 'KeyT' },
    { id: 'blur', label: 'Pixelate', key: 'B', code: 'KeyB' },
  ];
  /** Stroke width and text size in CSS pixels; scaled to screen pixels when drawn. */
  const STROKE_CSS = 4;
  const MARKER_CSS = 18;
  const TEXT_CSS = 22;

  let deps = null;
  let enabled = false;
  let session = null; // { rect, marks, draft, tool, colour }
  let toggleButton = null;
  let bar = null;
  let textInput = null;

  function readEnabled() {
    try {
      return window.localStorage.getItem(STORAGE_KEY) === 'on';
    } catch {
      return false;
    }
  }

  function writeEnabled(value) {
    try {
      window.localStorage.setItem(STORAGE_KEY, value ? 'on' : 'off');
    } catch {
      // Remembering the toggle is a convenience; it works for this snip either way.
    }
  }

  function scale() {
    return deps.state.metrics?.sx || 1;
  }

  function setEnabled(value) {
    enabled = value;
    writeEnabled(value);
    toggleButton.setAttribute('aria-pressed', String(value));
  }

  function button(className, title, html, onClick) {
    const element = document.createElement('button');
    element.type = 'button';
    element.className = className;
    element.title = title;
    element.innerHTML = html;
    element.addEventListener('click', (event) => {
      event.stopPropagation();
      // A mouse click leaves the keys to the overlay (and no stale focus ring for the next snip).
      if (event.detail > 0) element.blur();
      onClick();
    });
    return element;
  }

  function buildBar() {
    bar = document.createElement('div');
    bar.className = 'toolbar draw-bar';
    bar.setAttribute('role', 'toolbar');
    bar.setAttribute('aria-label', 'Draw on the selection');
    bar.hidden = true;
    for (const tool of TOOLS) {
      const element = button(
        'tool-button draw-tool',
        `${tool.label} (${tool.key})`,
        `<span class="tool-key" aria-hidden="true">[${tool.key.toLowerCase()}]</span><span class="tool-label">${tool.label.toLowerCase()}</span>`,
        () => selectTool(tool.id),
      );
      element.dataset.tool = tool.id;
      bar.append(element);
    }
    for (const colour of COLOURS) {
      const element = button('colour-dot', colour, '', () => selectColour(colour));
      element.style.background = colour;
      element.dataset.colour = colour;
      element.dataset.contrast = swatchContrast(colour);
      bar.append(element);
    }
    bar.append(button('tool-button draw-undo', 'Undo (Ctrl+Z)', '<span class="tool-label">undo</span>', undo));
    bar.append(button('tool-button draw-done', 'Keep the snip (Enter)', '<span class="tool-label">done</span>', finish));
    bar.addEventListener('pointerdown', (event) => event.stopPropagation());
    document.body.append(bar);
  }

  function init(dependencies) {
    deps = dependencies;
    toggleButton = document.getElementById('drawToggle');
    enabled = readEnabled();
    toggleButton.setAttribute('aria-pressed', String(enabled));
    toggleButton.addEventListener('click', () => setEnabled(!enabled));
    buildBar();
  }

  function selectTool(tool) {
    if (!session) return;
    commitText();
    session.tool = tool;
    refreshBar();
  }

  function selectColour(colour) {
    if (!session) return;
    session.colour = colour;
    if (textInput) {
      applyTextInputStyle(textInput, { color: colour, outline: true, strokePx: textStrokeWidth(TEXT_CSS) });
    }
    refreshBar();
  }

  function refreshBar() {
    for (const element of bar.querySelectorAll('[data-tool]')) {
      element.setAttribute('aria-pressed', String(element.dataset.tool === session.tool));
    }
    for (const element of bar.querySelectorAll('[data-colour]')) {
      element.setAttribute('aria-pressed', String(element.dataset.colour === session.colour));
    }
  }

  /** Under the selection, or above it when there is no room below, clamped to the active monitor. */
  function placeBar() {
    if (!session || !deps.state.metrics) return;
    const { rect: canvasRect, sx, sy } = deps.state.metrics;
    const selection = session.rect;
    bar.hidden = false;
    // The same size as the mode bar on this monitor.
    const barScale = deps.barScale();
    bar.style.transformOrigin = '0 0';
    const width = bar.offsetWidth * barScale;
    const height = bar.offsetHeight * barScale;
    const bounds = deps.monitorBounds
      ? deps.monitorBounds({
        x: selection.x + selection.width / 2,
        y: selection.y + selection.height / 2,
      })
      : { left: 0, top: 0, right: canvasRect.width, bottom: canvasRect.height };
    const minLeft = bounds.left + 4;
    const maxLeft = Math.max(minLeft, bounds.right - width - 4);
    const left = Math.min(
      Math.max(minLeft, selection.x / sx + selection.width / sx / 2 - width / 2),
      maxLeft,
    );
    // Below the size badge the overlay draws under the selection's corner.
    let top = (selection.y + selection.height) / sy + 36;
    if (top + height > bounds.bottom - 4) top = selection.y / sy - height - 10;
    if (top < bounds.top + 4) top = (selection.y + selection.height) / sy - height - 10;
    top = Math.min(Math.max(bounds.top + 4, top), Math.max(bounds.top + 4, bounds.bottom - height - 4));
    bar.style.left = `${Math.round(canvasRect.left + left)}px`;
    bar.style.top = `${Math.round(canvasRect.top + top)}px`;
    bar.style.transform = `scale(${barScale.toFixed(3)})`;
  }

  /** Called when a rectangle drag ends: true when the selection now waits for drawing. */
  function begin(rect) {
    if (!enabled || !rect || rect.width < 3 || rect.height < 3) return false;
    session = { rect, marks: [], draft: null, tool: 'pen', colour: COLOURS[0] };
    refreshBar();
    placeBar();
    return true;
  }

  function isActive() {
    return session !== null;
  }

  function reset() {
    removeTextInput();
    session = null;
    if (bar) bar.hidden = true;
  }

  function inside(point) {
    const { x, y, width, height } = session.rect;
    return point.x >= x && point.y >= y && point.x <= x + width && point.y <= y + height;
  }

  function clampToSelection(point) {
    const { x, y, width, height } = session.rect;
    return {
      x: Math.min(Math.max(point.x, x), x + width),
      y: Math.min(Math.max(point.y, y), y + height),
    };
  }

  function newMark(point) {
    const width = Math.max(2, Math.round(STROKE_CSS * scale()));
    const colour = session.colour;
    switch (session.tool) {
      case 'pen':
        return { type: 'pen', points: [[point.x, point.y]], color: colour, width, outline: false };
      case 'highlighter':
        return {
          type: 'highlighter',
          points: [[point.x, point.y]],
          color: colour,
          width: Math.round(MARKER_CSS * scale()),
          outline: false,
        };
      case 'arrow':
        return { type: 'arrow', x1: point.x, y1: point.y, x2: point.x, y2: point.y, color: colour, width, outline: true };
      case 'rect':
        return { type: 'rect', x: point.x, y: point.y, w: 0, h: 0, color: colour, width, outline: false, fill: false };
      case 'blur':
        return { type: 'blur', x: point.x, y: point.y, w: 0, h: 0 };
      default:
        return null;
    }
  }

  function grow(mark, start, point) {
    if (mark.points) {
      mark.points.push([point.x, point.y]);
    } else if ('x1' in mark) {
      mark.x2 = point.x;
      mark.y2 = point.y;
    } else {
      mark.x = Math.min(start.x, point.x);
      mark.y = Math.min(start.y, point.y);
      mark.w = Math.abs(point.x - start.x);
      mark.h = Math.abs(point.y - start.y);
    }
  }

  /** Pointer handlers; pointerDown returns 'stroke' when pointer capture is needed, 'handled' otherwise. */
  function pointerDown(point, event) {
    if (!session) return false;
    commitText();
    if (!inside(point)) return 'handled';
    // Hold Alt or Ctrl to grab and move any already-drawn mark without leaving Draw mode.
    if (event.altKey || event.ctrlKey) {
      const index = hitMark(deps.context, session.marks, point, 6 * scale());
      if (index !== null) {
        session.draft = {
          kind: 'move',
          index,
          start: point,
          original: session.marks[index],
          moved: false,
        };
        deps.requestRedraw();
        return 'stroke';
      }
      return 'handled';
    }
    if (session.tool === 'text') {
      openTextInput(point, event);
      return 'handled';
    }
    const mark = newMark(point);
    if (mark) {
      session.draft = { kind: 'draw', mark, start: point };
      deps.requestRedraw();
      return 'stroke';
    }
    return 'handled';
  }

  function pointerMove(point) {
    if (!session) return false;
    if (session.draft) {
      if (session.draft.kind === 'move') {
        const dx = point.x - session.draft.start.x;
        const dy = point.y - session.draft.start.y;
        session.marks[session.draft.index] = moveMark(session.draft.original, dx, dy);
        if (dx !== 0 || dy !== 0) session.draft.moved = true;
      } else {
        grow(session.draft.mark, session.draft.start, clampToSelection(point));
      }
      deps.requestRedraw();
    }
    return true;
  }

  function pointerUp(point) {
    if (!session) return false;
    if (session.draft) {
      if (session.draft.kind === 'move') {
        if (point) {
          const dx = point.x - session.draft.start.x;
          const dy = point.y - session.draft.start.y;
          session.marks[session.draft.index] = moveMark(session.draft.original, dx, dy);
        }
      } else {
        if (point) {
          grow(session.draft.mark, session.draft.start, clampToSelection(point));
        }
        const { mark } = session.draft;
        const empty = ('w' in mark && (mark.w < 2 || mark.h < 2))
          || ('x1' in mark && Math.hypot(mark.x2 - mark.x1, mark.y2 - mark.y1) < 3);
        if (!empty) session.marks.push(mark);
      }
      session.draft = null;
      deps.requestRedraw();
    }
    return true;
  }

  function cancelDraft() {
    if (!session || !session.draft) return;
    if (session.draft.kind === 'move' && session.marks[session.draft.index]) {
      session.marks[session.draft.index] = session.draft.original;
    }
    session.draft = null;
    deps.requestRedraw();
  }

  function openTextInput(point, event) {
    const size = Math.round(TEXT_CSS * scale());
    textInput = document.createElement('input');
    textInput.className = 'draw-text';
    textInput.style.left = `${event.clientX}px`;
    textInput.style.top = `${event.clientY - TEXT_CSS / 2}px`;
    applyTextInputStyle(textInput, { color: session.colour, outline: true, strokePx: textStrokeWidth(TEXT_CSS) });
    textInput.dataset.x = String(point.x);
    textInput.dataset.y = String(point.y - size / 2);
    textInput.dataset.size = String(size);
    textInput.addEventListener('contextmenu', (menuEvent) => {
      // Allow right-clicking inside the text box without cancelling the whole snip.
      menuEvent.stopPropagation();
    });
    textInput.addEventListener('keydown', (keyEvent) => {
      keyEvent.stopPropagation();
      if (keyEvent.isComposing || keyEvent.keyCode === 229) return;
      if (keyEvent.key === 'Enter') {
        keyEvent.preventDefault();
        commitText();
      } else if (keyEvent.key === 'Escape') {
        keyEvent.preventDefault();
        removeTextInput();
      }
    });
    document.body.append(textInput);
    // After the pointer events of this click, so the canvas does not take the focus back.
    setTimeout(() => textInput?.focus(), 0);
  }

  function commitText() {
    if (!textInput || !session) {
      removeTextInput();
      return;
    }
    const text = textInput.value.trim();
    if (text) {
      session.marks.push({
        type: 'text',
        x: Number(textInput.dataset.x),
        y: Number(textInput.dataset.y),
        text,
        size: Number(textInput.dataset.size),
        color: session.colour,
        outline: true,
      });
    }
    removeTextInput();
    deps.requestRedraw();
  }

  function removeTextInput() {
    textInput?.remove();
    textInput = null;
  }

  function undo() {
    if (!session) return;
    session.marks.pop();
    deps.requestRedraw();
  }

  /** Keys while drawing; returns true when handled (the overlay then ignores the key). */
  function key(event) {
    if (!session) return false;
    if (event.target === textInput) return true;
    if (event.key === 'Escape') return false;
    if (event.key === 'Enter') {
      event.preventDefault();
      finish();
      return true;
    }
    if (event.ctrlKey && event.code === 'KeyZ') {
      event.preventDefault();
      undo();
      return true;
    }
    const tool = TOOLS.find((candidate) => candidate.code === event.code);
    if (tool && !event.ctrlKey && !event.altKey && !event.metaKey) {
      event.preventDefault();
      selectTool(tool.id);
    }
    // While drawing, the snip's own keys (modes, C, T) stay out of the way.
    return true;
  }

  /** Draws the marks over the selection on the overlay canvas (image pixels, identity transform). */
  function paint(context) {
    if (!session) return;
    const { x, y, width, height } = session.rect;
    context.save();
    context.setTransform(1, 0, 0, 1, 0, 0);
    context.beginPath();
    context.rect(x, y, width, height);
    context.clip();
    for (const mark of session.marks) drawMark(context, mark);
    if (session.draft?.kind === 'draw') drawMark(context, session.draft.mark);
    if (session.draft?.kind === 'move' && session.marks[session.draft.index]) {
      const b = markBounds(context, session.marks[session.draft.index]);
      context.save();
      context.setLineDash([5, 3]);
      context.lineWidth = 1.5;
      context.strokeStyle = '#4cc2ff';
      context.strokeRect(b.x - 3, b.y - 3, b.w + 6, b.h + 6);
      context.restore();
    }
    context.restore();
  }

  /** The selection with its marks, as raw RGBA, and hands it to the overlay to keep. */
  function finish() {
    if (!session) return;
    commitText();
    const { x, y, width, height } = session.rect;
    let drawn = null;
    if (session.marks.length > 0) {
      const target = document.createElement('canvas');
      target.width = width;
      target.height = height;
      const context = target.getContext('2d');
      context.drawImage(deps.state.frameCanvas, x, y, width, height, 0, 0, width, height);
      context.translate(-x, -y);
      for (const mark of session.marks) drawMark(context, mark);
      const pixels = context.getImageData(0, 0, width, height).data;
      drawn = { width, height, pixels };
    }
    bar.hidden = true;
    deps.keep(session.rect, drawn);
  }

  function showBar() {
    if (session && bar) {
      bar.hidden = false;
      placeBar();
    }
  }

  return {
    init,
    begin,
    isActive,
    reset,
    reposition: placeBar,
    showBar,
    cancelDraft,
    pointerDown,
    pointerMove,
    pointerUp,
    key,
    paint,
  };
})();
