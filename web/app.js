// SPDX-License-Identifier: MIT
// Zero-dependency browser host for crystalX WebAssembly.
// Each browser tab runs one full-viewport terminal; X11 apps launched from it
// open in their own browser tabs (`/?x11=<sid>&s=<session>&g=<gen>`), attaching
// back to the opener tab's WASM X11 server without loading a second WASM module
// or WebSocket. Uses direct same-origin `window.opener` attachment when
// available and falls back seamlessly to `BroadcastChannel` when `window.opener`
// is isolated/null. If the popup blocker intercepts `window.open()`, a
// bottom-right banner offers one-click "Open in tab" or "Show here".

const canvas = document.getElementById("screen");
const ctx = canvas.getContext("2d", { alpha: false });
const statusEl = document.getElementById("status");
const statusText = document.getElementById("status-text");
const reconnectBtn = document.getElementById("reconnect");
const toastsEl = document.getElementById("x11-toasts");
const inlineBar = document.getElementById("inline-bar");
const inlineTitle = document.getElementById("inline-title");
const inlineTermBtn = document.getElementById("inline-term");
const inlinePopoutBtn = document.getElementById("inline-popout");
const inlineCloseBtn = document.getElementById("inline-close");

const TERM_SURFACE = 0;

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function makeId() {
  if (typeof crypto !== "undefined" && crypto.getRandomValues) {
    const b = new Uint8Array(6);
    crypto.getRandomValues(b);
    return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  }
  return Math.random().toString(16).slice(2, 14);
}

const SESSION_ID = makeId();

let wasm = null;
let ws = null;
let audioCtx = null;
let nextGen = 1;

// Surface currently rendered on this browser tab's <canvas> (0 = terminal, or
// an X11 window id when shown inline via "Show here").
let mainSid = TERM_SURFACE;
let focusedSid = TERM_SURFACE;
let termTitle = "crystalX";
const mainCache = { img: null };

// Open X11 child browser tabs:
//   direct mode:  { kind: "direct", gen, win, canvas, ctx, img, title, closingFromWasm, w, h }
//   channel mode: { kind: "channel", gen, clientId, ch, title, win, missedPings, pingTimer, flushTimer }
const xTabs = new Map();
// Per-X11-surface generation counter + BroadcastChannel kept open for the
// lifetime of each X11 window (keyed by sid -> { gen, ch }).
const xChannels = new Map();
// Pending window.open() calls waiting for child tab to attach: sid -> { win, timer }
const pendingOpens = new Map();
// Deferred surface closes (allows child-tab reload to re-attach without killing the X11 app).
const pendingCloses = new Map();
// X11 windows not currently in a child tab (popup-blocked, backgrounded, or detached): sid -> { title }
const pendingX = new Map();
// All known X11 window titles: sid -> string
const xTitles = new Map();
// Cached CSS cursor per surface so inline switches & child attaches restore it.
const surfaceCursors = new Map();
// Queued host callbacks from WASM so JS never re-enters WASM while its RefCell
// is mutably borrowed.
const hostQueue = [];
let drainingHost = false;

function setStatus(msg, showReconnect = false, btnLabel = "Reconnect") {
  if (!msg) {
    statusEl.classList.add("hidden");
    return;
  }
  statusText.textContent = msg;
  reconnectBtn.textContent = btnLabel;
  reconnectBtn.style.display = showReconnect ? "inline-block" : "none";
  statusEl.classList.remove("hidden");
}

function readStr(ptr, len) {
  return decoder.decode(new Uint8Array(wasm.memory.buffer, ptr, len));
}

function withBytes(bytes, fn) {
  if (bytes.length === 0) {
    return fn(0, 0);
  }
  const ptr = wasm.wasm_alloc(bytes.length);
  new Uint8Array(wasm.memory.buffer, ptr, bytes.length).set(bytes);
  try {
    return fn(ptr, bytes.length);
  } finally {
    wasm.wasm_free(ptr, bytes.length);
  }
}

function playBell() {
  try {
    if (!audioCtx) audioCtx = new (window.AudioContext || window.webkitAudioContext)();
    if (audioCtx.state === "suspended") audioCtx.resume();
    const osc = audioCtx.createOscillator();
    const gain = audioCtx.createGain();
    osc.type = "sine";
    osc.frequency.value = 880;
    gain.gain.setValueAtTime(0.05, audioCtx.currentTime);
    gain.gain.exponentialRampToValueAtTime(0.0001, audioCtx.currentTime + 0.09);
    osc.connect(gain);
    gain.connect(audioCtx.destination);
    osc.start();
    osc.stop(audioCtx.currentTime + 0.09);
  } catch (_) {}
}

function getScale() {
  return Math.max(1, Math.min(4, Math.ceil(window.devicePixelRatio || 1)));
}

function modsFromEvent(e) {
  return (e.shiftKey ? 1 : 0) | (e.ctrlKey ? 2 : 0) | (e.altKey ? 4 : 0) | (e.metaKey ? 8 : 0);
}

function wsUrl() {
  const params = new URLSearchParams(location.search);
  const custom = params.get("ws");
  if (custom) return custom;
  const proto = location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${location.host}/ws`;
}

function channelName(sessionId, sid, gen) {
  return `crystalx-${sessionId}-${sid}-${gen}`;
}

function lockNameFor(sessionId, sid, gen) {
  return `crystalx-lock-${sessionId}-${sid}-${gen}`;
}

function clearPendingOpen(sid) {
  const p = pendingOpens.get(sid);
  if (p) {
    clearTimeout(p.timer);
    pendingOpens.delete(sid);
  }
}

function cancelPendingClose(sid) {
  const t = pendingCloses.get(sid);
  if (t) {
    clearTimeout(t);
    pendingCloses.delete(sid);
  }
}

function scheduleSurfaceClose(sid, delayMs = 500) {
  cancelPendingClose(sid);
  const t = setTimeout(() => {
    pendingCloses.delete(sid);
    if (!wasm || !xTitles.has(sid) || xTabs.has(sid) || mainSid === sid) return;
    wasm.wasm_surface_close(sid);
    drainHostEvents();
    // If the app declined WM_DELETE_WINDOW (e.g. "Save changes?" dialog),
    // restore a toast so the user can reopen and answer it.
    setTimeout(() => {
      if (xTitles.has(sid) && !xTabs.has(sid) && mainSid !== sid) {
        pendingX.set(sid, { title: xTitles.get(sid) || "X11" });
        renderToasts();
      }
    }, 400);
  }, delayMs);
  pendingCloses.set(sid, t);
}

function ensureSurfaceChannel(sid) {
  let slot = xChannels.get(sid);
  if (slot) return slot;
  const gen = nextGen++;
  let ch = null;
  if (typeof BroadcastChannel !== "undefined") {
    ch = new BroadcastChannel(channelName(SESSION_ID, sid, gen));
    ch.onmessage = (ev) => {
      const m = ev.data;
      if (!m) return;
      if (m.type === "attach") {
        attachChannelChild(sid, gen, ch, m, null);
      } else {
        handleChannelInput(sid, ch, m);
      }
    };
  }
  slot = { gen, ch };
  xChannels.set(sid, slot);
  return slot;
}

function closeSurfaceChannel(sid) {
  const slot = xChannels.get(sid);
  if (slot) {
    xChannels.delete(sid);
    if (slot.ch) {
      try { slot.ch.postMessage({ type: "closed" }); } catch (_) {}
      try { slot.ch.close(); } catch (_) {}
    }
  }
}

function applyMainCursor() {
  canvas.style.cursor = surfaceCursors.get(mainSid) || (mainSid === TERM_SURFACE ? "text" : "default");
}

function updateMainTitle() {
  if (mainSid === TERM_SURFACE) {
    document.title = termTitle;
  } else {
    document.title = `${xTitles.get(mainSid) || "X11"} — crystalX`;
  }
}

function updateInlineBar() {
  if (mainSid === TERM_SURFACE) {
    inlineBar.classList.add("hidden");
  } else {
    inlineTitle.textContent = xTitles.get(mainSid) || "X11";
    inlineBar.classList.remove("hidden");
  }
  updateMainTitle();
  applyMainCursor();
}

function renderToasts() {
  toastsEl.textContent = "";
  for (const [sid, info] of pendingX.entries()) {
    const pill = document.createElement("div");
    pill.className = "pill";
    pill.style.marginBottom = "6px";

    const label = document.createElement("span");
    label.className = "pill-title";
    label.textContent = info.title || "X11";

    const openBtn = document.createElement("button");
    openBtn.className = "btn btn-primary";
    openBtn.type = "button";
    openBtn.textContent = "Open in tab";
    openBtn.addEventListener("click", () => {
      tryOpenChildTab(sid, xTitles.get(sid) || "X11", true);
    });

    const inlineBtn = document.createElement("button");
    inlineBtn.className = "btn";
    inlineBtn.type = "button";
    inlineBtn.textContent = "Show here";
    inlineBtn.addEventListener("click", () => showInline(sid));

    const closeBtn = document.createElement("button");
    closeBtn.className = "btn-close";
    closeBtn.type = "button";
    closeBtn.title = "Close window";
    closeBtn.textContent = "×";
    closeBtn.addEventListener("click", () => {
      if (wasm) {
        wasm.wasm_surface_close(sid);
        drainHostEvents();
      }
    });

    pill.append(label, openBtn, inlineBtn, closeBtn);
    toastsEl.appendChild(pill);
  }
}

function blitSurface(sid, cvs, ctx2d, cache) {
  if (!wasm || !wasm.wasm_surface_render(sid)) return;
  const ptr = wasm.wasm_surface_fb_ptr(sid);
  const w = wasm.wasm_surface_fb_w(sid);
  const h = wasm.wasm_surface_fb_h(sid);
  if (w <= 0 || h <= 0) return;
  if (cvs.width !== w || cvs.height !== h) {
    cvs.width = w;
    cvs.height = h;
    cache.img = null;
  }
  const pixels = new Uint8ClampedArray(wasm.memory.buffer, ptr, w * h * 4);
  if (!cache.img || cache.img.width !== w || cache.img.height !== h) {
    cache.img = ctx2d.createImageData(w, h);
  }
  cache.img.data.set(pixels);
  ctx2d.putImageData(cache.img, 0, 0);
}

function flushChannelTabNow(sid) {
  const entry = xTabs.get(sid);
  if (!entry || entry.kind !== "channel" || !wasm) return;
  if (!wasm.wasm_surface_render(sid)) return;
  const ptr = wasm.wasm_surface_fb_ptr(sid);
  const w = wasm.wasm_surface_fb_w(sid);
  const h = wasm.wasm_surface_fb_h(sid);
  if (w <= 0 || h <= 0) return;
  const copy = new Uint8ClampedArray(w * h * 4);
  copy.set(new Uint8ClampedArray(wasm.memory.buffer, ptr, w * h * 4));
  try {
    entry.ch.postMessage({ type: "frame", clientId: entry.clientId, w, h, pixels: copy });
  } catch (_) {}
}

function scheduleChannelFlush(sid) {
  const entry = xTabs.get(sid);
  if (!entry || entry.kind !== "channel" || entry.flushTimer) return;
  // Coalesce bursts of WebSocket X11 packets to ~60 Hz so BroadcastChannel is
  // never flooded with dozens of intermediate RGBA frames per draw burst.
  entry.flushTimer = setTimeout(() => {
    entry.flushTimer = null;
    flushChannelTabNow(sid);
  }, 16);
}

function scheduleAllChannelFlushes() {
  for (const [sid, entry] of xTabs.entries()) {
    if (entry.kind === "channel") {
      scheduleChannelFlush(sid);
    }
  }
}

function shouldPassToBrowser(e, sid) {
  const k = (e.key || "").toLowerCase();
  // Let browser handle paste so the native paste event fires cleanly (keep
  // Ctrl+Shift+V native to X11 apps such as xterm, where Ctrl+Shift+V is a
  // keybinding; Cmd+V works on both).
  if (e.metaKey && k === "v") return true;
  if (sid === TERM_SURFACE && e.ctrlKey && e.shiftKey && k === "v") return true;
  // On macOS, let Cmd+* shortcuts (Cmd+T, Cmd+W, Cmd+1..9, Cmd+R, Cmd+L,
  // Cmd+Q, Cmd+Option+I, etc.) control real browser tabs/windows; only keep
  // Cmd+C in the terminal so selection copy works.
  if (e.metaKey) {
    if (sid === TERM_SURFACE && k === "c") return false;
    return true;
  }
  // Browser reload, DevTools, and Ctrl+Tab / Ctrl+PageUp/Down tab switching.
  if (k === "f5" || k === "f12") return true;
  if (e.ctrlKey && (k === "tab" || k === "pageup" || k === "pagedown")) return true;
  if (e.ctrlKey && e.shiftKey && (k === "i" || k === "t" || k === "w")) return true;
  return false;
}

function sendWasmKey(sid, code, key, pressed, repeat, mods) {
  if (!wasm) return;
  const codeBytes = encoder.encode(code || "");
  const keyBytes = encoder.encode(key || "");
  const codePtr = codeBytes.length > 0 ? wasm.wasm_alloc(codeBytes.length) : 0;
  const keyPtr = keyBytes.length > 0 ? wasm.wasm_alloc(keyBytes.length) : 0;
  if (codeBytes.length > 0) {
    new Uint8Array(wasm.memory.buffer, codePtr, codeBytes.length).set(codeBytes);
  }
  if (keyBytes.length > 0) {
    new Uint8Array(wasm.memory.buffer, keyPtr, keyBytes.length).set(keyBytes);
  }
  try {
    wasm.wasm_surface_key(
      sid,
      codePtr,
      codeBytes.length,
      keyPtr,
      keyBytes.length,
      pressed ? 1 : 0,
      repeat ? 1 : 0,
      mods
    );
  } finally {
    if (codeBytes.length > 0) wasm.wasm_free(codePtr, codeBytes.length);
    if (keyBytes.length > 0) wasm.wasm_free(keyPtr, keyBytes.length);
  }
}

function bindSurfaceEvents(win, cvs, getSid) {
  const suppressedCodes = new Set();

  cvs.addEventListener("pointermove", (e) => {
    if (!wasm) return;
    const r = cvs.getBoundingClientRect();
    wasm.wasm_surface_mouse_move(getSid(), e.clientX - r.left, e.clientY - r.top);
    drainHostEvents();
  });

  cvs.addEventListener("pointerdown", (e) => {
    if (!wasm) return;
    cvs.focus();
    try { cvs.setPointerCapture(e.pointerId); } catch (_) {}
    const r = cvs.getBoundingClientRect();
    const sid = getSid();
    focusedSid = sid;
    wasm.wasm_surface_mouse_move(sid, e.clientX - r.left, e.clientY - r.top);
    wasm.wasm_surface_mouse_button(sid, e.button, 1, modsFromEvent(e));
    drainHostEvents();
    e.preventDefault();
  });

  cvs.addEventListener("pointerup", (e) => {
    if (!wasm) return;
    try { cvs.releasePointerCapture(e.pointerId); } catch (_) {}
    const r = cvs.getBoundingClientRect();
    const sid = getSid();
    wasm.wasm_surface_mouse_move(sid, e.clientX - r.left, e.clientY - r.top);
    wasm.wasm_surface_mouse_button(sid, e.button, 0, modsFromEvent(e));
    drainHostEvents();
    e.preventDefault();
  });

  cvs.addEventListener("contextmenu", (e) => e.preventDefault());

  cvs.addEventListener(
    "wheel",
    (e) => {
      if (!wasm) return;
      e.preventDefault();
      let dx = e.deltaX;
      let dy = e.deltaY;
      if (e.deltaMode === 1) {
        dx *= 20;
        dy *= 20;
      } else if (e.deltaMode === 2) {
        dx *= win.innerWidth;
        dy *= win.innerHeight;
      }
      wasm.wasm_surface_wheel(getSid(), dx, dy, modsFromEvent(e));
      drainHostEvents();
    },
    { passive: false }
  );

  function sendKey(e, pressed) {
    if (!wasm) return;
    const sid = getSid();
    const code = e.code || "";
    if (pressed) {
      if (shouldPassToBrowser(e, sid)) {
        if (code) suppressedCodes.add(code);
        return;
      }
    } else if (code && suppressedCodes.delete(code)) {
      return;
    } else if (shouldPassToBrowser(e, sid)) {
      return;
    }
    e.preventDefault();
    sendWasmKey(sid, code, e.key, pressed, e.repeat, modsFromEvent(e));
    drainHostEvents();
  }

  win.addEventListener("keydown", (e) => sendKey(e, true));
  win.addEventListener("keyup", (e) => sendKey(e, false));

  win.addEventListener("paste", (e) => {
    if (!wasm) return;
    const text = e.clipboardData ? e.clipboardData.getData("text/plain") : "";
    if (!text) return;
    e.preventDefault();
    withBytes(encoder.encode(text), (ptr, len) => wasm.wasm_surface_paste(getSid(), ptr, len));
    drainHostEvents();
  });

  win.addEventListener("focus", () => {
    if (!wasm) return;
    const sid = getSid();
    focusedSid = sid;
    wasm.wasm_surface_focus(sid, 1);
    drainHostEvents();
    const clip = win.navigator && win.navigator.clipboard;
    if (clip && clip.readText) {
      clip.readText().then((t) => {
        if (t && wasm) {
          withBytes(encoder.encode(t), (ptr, len) => wasm.wasm_clipboard(ptr, len));
          drainHostEvents();
        }
      }).catch(() => {});
    }
  });

  win.addEventListener("blur", () => {
    suppressedCodes.clear();
    if (!wasm) return;
    wasm.wasm_surface_focus(getSid(), 0);
    drainHostEvents();
  });

  win.addEventListener("resize", () => {
    if (!wasm) return;
    wasm.wasm_surface_resize(
      getSid(),
      Math.max(320, win.innerWidth),
      Math.max(200, win.innerHeight)
    );
    drainHostEvents();
  });
}

function exitInlineIfShowing(sid) {
  if (mainSid === sid) {
    mainSid = TERM_SURFACE;
    if (wasm) {
      wasm.wasm_surface_resize(
        TERM_SURFACE,
        Math.max(320, window.innerWidth),
        Math.max(200, window.innerHeight)
      );
      wasm.wasm_surface_mark_dirty(TERM_SURFACE);
    }
    mainCache.img = null;
    updateInlineBar();
    blitSurface(TERM_SURFACE, canvas, ctx, mainCache);
  }
}

function stopChannelTimers(entry) {
  if (entry.pingTimer) {
    clearInterval(entry.pingTimer);
    entry.pingTimer = null;
  }
  if (entry.flushTimer) {
    clearTimeout(entry.flushTimer);
    entry.flushTimer = null;
  }
}

function closeXTabEntry(sid, entry, notifyChannelClosed = true) {
  if (entry.kind === "direct") {
    entry.closingFromWasm = true;
    try { entry.win.close(); } catch (_) {}
  } else if (entry.kind === "channel") {
    stopChannelTimers(entry);
    if (notifyChannelClosed) {
      closeSurfaceChannel(sid);
    } else {
      try { entry.ch.postMessage({ type: "closed", clientId: entry.clientId }); } catch (_) {}
    }
    try { if (entry.win && !entry.win.closed) entry.win.close(); } catch (_) {}
  }
  xTabs.delete(sid);
}

function attachChildTab(sid, sessionId, gen, childWin, childCanvas) {
  const slot = xChannels.get(sid);
  if (!wasm || !xTitles.has(sid) || sessionId !== SESSION_ID || !slot || slot.gen !== gen) {
    return false;
  }
  clearPendingOpen(sid);
  cancelPendingClose(sid);
  pendingX.delete(sid);

  const prev = xTabs.get(sid);
  if (prev && (prev.kind !== "direct" || prev.win !== childWin)) {
    closeXTabEntry(sid, prev, false);
  }
  exitInlineIfShowing(sid);
  renderToasts();

  const title = xTitles.get(sid) || "X11";
  childWin.document.title = `${title} — crystalX`;
  childCanvas.style.cursor = surfaceCursors.get(sid) || "default";
  const childCtx = childCanvas.getContext("2d", { alpha: false });
  const w = Math.max(320, childWin.innerWidth || window.innerWidth);
  const h = Math.max(200, childWin.innerHeight || window.innerHeight);
  const entry = {
    kind: "direct",
    gen,
    win: childWin,
    canvas: childCanvas,
    ctx: childCtx,
    img: null,
    title,
    closingFromWasm: false,
    w,
    h,
  };
  xTabs.set(sid, entry);
  focusedSid = sid;

  bindSurfaceEvents(childWin, childCanvas, () => sid);

  function onChildClosed() {
    const cur = xTabs.get(sid);
    if (cur !== entry) return;
    xTabs.delete(sid);
    if (!entry.closingFromWasm && wasm) {
      scheduleSurfaceClose(sid, 500);
    }
  }
  childWin.addEventListener("pagehide", onChildClosed);
  childWin.addEventListener("unload", onChildClosed);

  wasm.wasm_surface_resize(sid, w, h);
  wasm.wasm_surface_mark_dirty(sid);
  wasm.wasm_surface_focus(sid, 1);
  drainHostEvents();

  // Each child tab drives its own rAF so it runs at full 60 FPS even when the
  // opener terminal tab is in the background.
  function tickChild() {
    if (xTabs.get(sid) !== entry) return;
    if (childWin.closed) {
      onChildClosed();
      return;
    }
    const cw = Math.max(320, childWin.innerWidth || 0);
    const ch = Math.max(200, childWin.innerHeight || 0);
    if (childWin.innerWidth > 0 && (cw !== entry.w || ch !== entry.h)) {
      entry.w = cw;
      entry.h = ch;
      wasm.wasm_surface_resize(sid, cw, ch);
      drainHostEvents();
    }
    blitSurface(sid, childCanvas, childCtx, entry);
    childWin.requestAnimationFrame(tickChild);
  }
  blitSurface(sid, childCanvas, childCtx, entry);
  childWin.requestAnimationFrame(tickChild);
  childWin.focus();
  childCanvas.focus();
  return true;
}

function attachChannelChild(sid, gen, ch, msg, popupWin) {
  const slot = xChannels.get(sid);
  const clientId = msg.clientId || "";
  if (!wasm || !xTitles.has(sid) || !slot || slot.gen !== gen) {
    try { ch.postMessage({ type: "closed", clientId }); } catch (_) {}
    return;
  }
  const p = pendingOpens.get(sid);
  const winRef = popupWin || (p ? p.win : null);
  clearPendingOpen(sid);
  cancelPendingClose(sid);
  pendingX.delete(sid);

  const prev = xTabs.get(sid);
  if (prev) {
    closeXTabEntry(sid, prev, false);
  }
  exitInlineIfShowing(sid);
  renderToasts();

  const title = xTitles.get(sid) || "X11";
  const entry = {
    kind: "channel",
    gen,
    clientId,
    ch,
    title,
    win: winRef,
    missedPings: 0,
    pingTimer: null,
    flushTimer: null,
  };
  xTabs.set(sid, entry);
  focusedSid = sid;

  // Detect abrupt child tab close/crash:
  // - In secure contexts (HTTPS/localhost), Web Locks fire cleanly on tab close
  //   (with 500 ms grace so a child-tab reload can re-attach).
  // - On plain HTTP where Web Locks aren't available, a ping/pong check detaches
  //   unresponsive tabs back to the pendingX toast instead of killing the X11 app
  //   (preventing data loss from browser tab freezing or laptop sleep).
  if (msg.hasLock && typeof navigator !== "undefined" && navigator.locks && navigator.locks.request) {
    const lockName = lockNameFor(SESSION_ID, sid, gen);
    navigator.locks.request(lockName, () => {
      if (xTabs.get(sid) === entry) {
        stopChannelTimers(entry);
        xTabs.delete(sid);
        scheduleSurfaceClose(sid, 500);
      }
    }).catch(() => {});
  } else {
    entry.pingTimer = setInterval(() => {
      if (xTabs.get(sid) !== entry) {
        stopChannelTimers(entry);
        return;
      }
      entry.missedPings += 1;
      if (entry.missedPings > 3) {
        stopChannelTimers(entry);
        xTabs.delete(sid);
        if (xTitles.has(sid) && mainSid !== sid) {
          pendingX.set(sid, { title: xTitles.get(sid) || "X11" });
          renderToasts();
        }
        return;
      }
      try { ch.postMessage({ type: "ping", clientId }); } catch (_) {}
    }, 1500);
  }

  const cursor = surfaceCursors.get(sid) || "default";
  try { ch.postMessage({ type: "attached", clientId, title, cursor }); } catch (_) {}

  const w = Math.max(320, msg.w || window.innerWidth);
  const h = Math.max(200, msg.h || window.innerHeight);
  wasm.wasm_surface_resize(sid, w, h);
  wasm.wasm_surface_mark_dirty(sid);
  wasm.wasm_surface_focus(sid, 1);
  drainHostEvents();
  flushChannelTabNow(sid);
}

function handleChannelInput(sid, ch, m) {
  const entry = xTabs.get(sid);
  if (!wasm || !entry || entry.kind !== "channel" || entry.ch !== ch) return;
  if (m.clientId && entry.clientId && m.clientId !== entry.clientId) return;
  entry.missedPings = 0;
  switch (m.type) {
    case "pong":
      return;
    case "mouse_move":
      wasm.wasm_surface_mouse_move(sid, m.x, m.y);
      break;
    case "mouse_btn":
      if (m.pressed) focusedSid = sid;
      wasm.wasm_surface_mouse_move(sid, m.x, m.y);
      wasm.wasm_surface_mouse_button(sid, m.btn, m.pressed ? 1 : 0, m.mods);
      break;
    case "wheel":
      wasm.wasm_surface_wheel(sid, m.dx, m.dy, m.mods);
      break;
    case "key":
      sendWasmKey(sid, m.code, m.key, m.pressed, m.repeat, m.mods);
      break;
    case "paste":
      if (m.text) {
        withBytes(encoder.encode(m.text), (ptr, len) => wasm.wasm_surface_paste(sid, ptr, len));
      }
      break;
    case "clipboard":
      if (m.text) {
        withBytes(encoder.encode(m.text), (ptr, len) => wasm.wasm_clipboard(ptr, len));
      }
      break;
    case "focus":
      if (m.focused) focusedSid = sid;
      wasm.wasm_surface_focus(sid, m.focused ? 1 : 0);
      break;
    case "resize":
      wasm.wasm_surface_resize(sid, Math.max(320, m.w), Math.max(200, m.h));
      break;
    case "close":
      stopChannelTimers(entry);
      xTabs.delete(sid);
      scheduleSurfaceClose(sid, 500);
      return;
  }
  drainHostEvents();
  scheduleChannelFlush(sid);
}

function tryOpenChildTab(sid, title, fromUserGesture = false) {
  const existing = xTabs.get(sid);
  if (existing) {
    if (existing.kind === "direct" && !existing.win.closed) {
      existing.win.focus();
      return true;
    }
    if (existing.kind === "channel") {
      try { existing.ch.postMessage({ type: "focus", clientId: existing.clientId }); } catch (_) {}
      if (existing.win && !existing.win.closed) existing.win.focus();
      return true;
    }
  }

  const slot = ensureSurfaceChannel(sid);
  clearPendingOpen(sid);

  let popupWin = null;
  try {
    popupWin = window.open(
      `/?x11=${sid}&s=${encodeURIComponent(SESSION_ID)}&g=${slot.gen}`,
      "_blank"
    );
  } catch (_) {
    popupWin = null;
  }

  const graceMs = !popupWin || popupWin.closed ? 400 : (fromUserGesture ? 1500 : 800);
  const timer = setTimeout(() => {
    pendingOpens.delete(sid);
    if (!xTabs.has(sid) && xTitles.has(sid) && mainSid !== sid) {
      pendingX.set(sid, { title: xTitles.get(sid) || title });
      renderToasts();
    }
  }, graceMs);
  pendingOpens.set(sid, { win: popupWin, timer });
  return Boolean(popupWin && !popupWin.closed);
}

function enqueueHost(ev) {
  hostQueue.push(ev);
  if (!drainingHost) {
    queueMicrotask(drainHostEvents);
  }
}

function drainHostEvents() {
  if (drainingHost) return;
  drainingHost = true;
  try {
    while (hostQueue.length > 0) {
      const ev = hostQueue.shift();
      handleHostEvent(ev);
    }
  } finally {
    drainingHost = false;
  }
}

function handleHostEvent(ev) {
  switch (ev.type) {
    case "open": {
      const { sid, title } = ev;
      xTitles.set(sid, title);
      tryOpenChildTab(sid, title, false);
      break;
    }
    case "close": {
      const { sid } = ev;
      if (sid === TERM_SURFACE) {
        // Keep any detached/still-running X11 tabs alive until the WebSocket closes.
        setStatus("Shell exited", true);
        return;
      }
      clearPendingOpen(sid);
      cancelPendingClose(sid);
      closeSurfaceChannel(sid);
      xTitles.delete(sid);
      pendingX.delete(sid);
      surfaceCursors.delete(sid);
      const entry = xTabs.get(sid);
      if (entry) {
        closeXTabEntry(sid, entry, false);
      }
      if (mainSid === sid) {
        mainSid = TERM_SURFACE;
        focusedSid = TERM_SURFACE;
        if (wasm) {
          wasm.wasm_surface_resize(
            TERM_SURFACE,
            Math.max(320, window.innerWidth),
            Math.max(200, window.innerHeight)
          );
          wasm.wasm_surface_mark_dirty(TERM_SURFACE);
          wasm.wasm_surface_focus(TERM_SURFACE, 1);
        }
        mainCache.img = null;
        updateInlineBar();
        canvas.focus();
      }
      renderToasts();
      break;
    }
    case "title": {
      const { sid, title } = ev;
      if (sid === TERM_SURFACE) {
        termTitle = title ? `${title} — crystalX` : "crystalX";
        updateMainTitle();
        return;
      }
      const label = title || "X11";
      xTitles.set(sid, label);
      const entry = xTabs.get(sid);
      if (entry) {
        entry.title = label;
        if (entry.kind === "direct" && !entry.win.closed) {
          entry.win.document.title = `${label} — crystalX`;
        } else if (entry.kind === "channel") {
          try {
            entry.ch.postMessage({ type: "title", clientId: entry.clientId, title: label });
          } catch (_) {}
        }
      }
      if (pendingX.has(sid)) {
        pendingX.set(sid, { title: label });
        renderToasts();
      }
      if (mainSid === sid) {
        updateInlineBar();
      }
      break;
    }
    case "cursor": {
      const { sid, css } = ev;
      surfaceCursors.set(sid, css);
      if (sid === mainSid) {
        canvas.style.cursor = css;
      } else {
        const entry = xTabs.get(sid);
        if (entry) {
          if (entry.kind === "direct" && !entry.win.closed) {
            entry.canvas.style.cursor = css;
          } else if (entry.kind === "channel") {
            try {
              entry.ch.postMessage({ type: "cursor", clientId: entry.clientId, css });
            } catch (_) {}
          }
        }
      }
      break;
    }
    case "focus": {
      const { sid } = ev;
      if (sid === TERM_SURFACE) {
        window.focus();
        return;
      }
      const entry = xTabs.get(sid);
      if (entry) {
        if (entry.kind === "direct" && !entry.win.closed) {
          entry.win.focus();
        } else if (entry.kind === "channel") {
          try { entry.ch.postMessage({ type: "focus", clientId: entry.clientId }); } catch (_) {}
        }
      }
      break;
    }
    case "clipboard_write": {
      const { text } = ev;
      const entry = focusedSid !== mainSid ? xTabs.get(focusedSid) : null;
      if (entry && entry.kind === "direct" && !entry.win.closed) {
        const clip = entry.win.navigator && entry.win.navigator.clipboard;
        if (clip && clip.writeText) {
          clip.writeText(text).catch(() => {});
          return;
        }
      } else if (entry && entry.kind === "channel") {
        try {
          entry.ch.postMessage({ type: "clipboard_write", clientId: entry.clientId, text });
          return;
        } catch (_) {}
      }
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).catch(() => {});
      }
      break;
    }
  }
}

function showInline(sid) {
  if (mainSid === sid) return;
  clearPendingOpen(sid);
  cancelPendingClose(sid);
  if (mainSid !== TERM_SURFACE) {
    pendingX.set(mainSid, { title: xTitles.get(mainSid) || "X11" });
  }
  pendingX.delete(sid);
  const old = mainSid;
  mainSid = sid;
  focusedSid = sid;
  if (wasm) {
    wasm.wasm_surface_focus(old, 0);
    wasm.wasm_surface_resize(sid, Math.max(320, window.innerWidth), Math.max(200, window.innerHeight));
    wasm.wasm_surface_mark_dirty(sid);
    wasm.wasm_surface_focus(sid, 1);
    drainHostEvents();
  }
  mainCache.img = null;
  updateInlineBar();
  renderToasts();
  canvas.focus();
  blitSurface(mainSid, canvas, ctx, mainCache);
}

function showTerminal() {
  if (mainSid === TERM_SURFACE) return;
  const prev = mainSid;
  if (xTitles.has(prev) && !xTabs.has(prev)) {
    pendingX.set(prev, { title: xTitles.get(prev) || "X11" });
  }
  mainSid = TERM_SURFACE;
  focusedSid = TERM_SURFACE;
  if (wasm) {
    wasm.wasm_surface_focus(prev, 0);
    wasm.wasm_surface_resize(TERM_SURFACE, Math.max(320, window.innerWidth), Math.max(200, window.innerHeight));
    wasm.wasm_surface_mark_dirty(TERM_SURFACE);
    wasm.wasm_surface_focus(TERM_SURFACE, 1);
    drainHostEvents();
  }
  mainCache.img = null;
  updateInlineBar();
  renderToasts();
  canvas.focus();
  blitSurface(mainSid, canvas, ctx, mainCache);
}

function closeAllChildTabs() {
  for (const sid of Array.from(pendingOpens.keys())) {
    const p = pendingOpens.get(sid);
    clearPendingOpen(sid);
    try { if (p && p.win && !p.win.closed) p.win.close(); } catch (_) {}
  }
  for (const sid of Array.from(pendingCloses.keys())) {
    cancelPendingClose(sid);
  }
  for (const [sid, entry] of Array.from(xTabs.entries())) {
    closeXTabEntry(sid, entry, false);
  }
  for (const sid of Array.from(xChannels.keys())) {
    closeSurfaceChannel(sid);
  }
}

function connectWs() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) {
    return;
  }
  setStatus("Connecting…", false);
  const sock = new WebSocket(wsUrl());
  sock.binaryType = "arraybuffer";
  ws = sock;

  sock.addEventListener("open", () => {
    setStatus(null);
    canvas.focus();
  });

  sock.addEventListener("message", (ev) => {
    if (!(ev.data instanceof ArrayBuffer) || !wasm) return;
    const bytes = new Uint8Array(ev.data);
    withBytes(bytes, (ptr, len) => wasm.wasm_ws_msg(ptr, len));
    drainHostEvents();
    // Direct child tabs render on their own childWin.requestAnimationFrame;
    // coalesce BroadcastChannel child flushes to ~60 Hz.
    scheduleAllChannelFlushes();
  });

  sock.addEventListener("close", () => {
    if (ws === sock) {
      ws = null;
      if (wasm) {
        wasm.wasm_ws_closed();
        drainHostEvents();
      }
      closeAllChildTabs();
      pendingX.clear();
      xTitles.clear();
      surfaceCursors.clear();
      if (mainSid !== TERM_SURFACE) {
        mainSid = TERM_SURFACE;
        focusedSid = TERM_SURFACE;
        updateInlineBar();
      }
      renderToasts();
      setStatus("Disconnected from device", true);
    }
  });

  sock.addEventListener("error", () => {
    setStatus("Connection error", true);
  });
}

function renderMainFrame() {
  // Reap any direct child tabs that closed without firing unload.
  for (const [sid, entry] of Array.from(xTabs.entries())) {
    if (entry.kind === "direct" && entry.win.closed) {
      xTabs.delete(sid);
      if (!entry.closingFromWasm && wasm) {
        scheduleSurfaceClose(sid, 500);
      }
    }
  }
  blitSurface(mainSid, canvas, ctx, mainCache);
  requestAnimationFrame(renderMainFrame);
}

function startX11Child(sid, sessionId, gen) {
  document.documentElement.style.background = "#0d0f12";
  document.body.style.background = "#0d0f12";
  inlineBar.classList.add("hidden");
  setStatus(null);

  function showClosed() {
    document.title = "crystalX";
    setStatus("X11 window closed", true, "New terminal");
    reconnectBtn.onclick = () => location.replace("/");
  }

  if (!Number.isInteger(sid) || sid <= 0 || !sessionId || !Number.isInteger(gen) || gen <= 0) {
    showClosed();
    return;
  }

  // Fast path: direct same-origin window.opener attach (zero-copy WASM access).
  try {
    if (
      window.opener &&
      !window.opener.closed &&
      typeof window.opener.__crystalxAttach === "function" &&
      window.opener.__crystalxAttach(sid, sessionId, gen, window, canvas)
    ) {
      return;
    }
  } catch (_) {}

  // Universal fallback: BroadcastChannel (works even when window.opener is null).
  if (typeof BroadcastChannel === "undefined") {
    showClosed();
    return;
  }

  const clientId = makeId();
  const ch = new BroadcastChannel(channelName(sessionId, sid, gen));
  const imgCache = { img: null };
  const suppressedCodes = new Set();
  let attached = false;
  let closedByParent = false;
  let releaseLock = null;

  function dropLock() {
    if (releaseLock) {
      const fn = releaseLock;
      releaseLock = null;
      fn();
    }
  }

  const attachTimer = setTimeout(() => {
    if (!attached) {
      dropLock();
      try { ch.close(); } catch (_) {}
      showClosed();
    }
  }, 1500);

  ch.onmessage = (ev) => {
    const m = ev.data;
    if (!m) return;
    if (m.clientId && m.clientId !== clientId) return;
    switch (m.type) {
      case "attached":
        attached = true;
        clearTimeout(attachTimer);
        document.title = `${m.title || "X11"} — crystalX`;
        if (m.cursor) canvas.style.cursor = m.cursor;
        canvas.focus();
        break;
      case "frame": {
        attached = true;
        clearTimeout(attachTimer);
        const { w, h, pixels } = m;
        if (w > 0 && h > 0 && pixels) {
          if (canvas.width !== w || canvas.height !== h) {
            canvas.width = w;
            canvas.height = h;
            imgCache.img = null;
          }
          if (!imgCache.img || imgCache.img.width !== w || imgCache.img.height !== h) {
            imgCache.img = ctx.createImageData(w, h);
          }
          imgCache.img.data.set(pixels);
          ctx.putImageData(imgCache.img, 0, 0);
        }
        break;
      }
      case "title":
        document.title = `${m.title || "X11"} — crystalX`;
        break;
      case "cursor":
        canvas.style.cursor = m.css || "default";
        break;
      case "ping":
        try { ch.postMessage({ type: "pong", clientId }); } catch (_) {}
        break;
      case "focus":
        window.focus();
        canvas.focus();
        break;
      case "clipboard_write":
        if (m.text && navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(m.text).catch(() => {});
        }
        break;
      case "closed":
        closedByParent = true;
        clearTimeout(attachTimer);
        dropLock();
        try { ch.close(); } catch (_) {}
        try { window.close(); } catch (_) {}
        showClosed();
        break;
    }
  };

  canvas.addEventListener("pointermove", (e) => {
    if (!attached) return;
    const r = canvas.getBoundingClientRect();
    ch.postMessage({ type: "mouse_move", clientId, x: e.clientX - r.left, y: e.clientY - r.top });
  });

  canvas.addEventListener("pointerdown", (e) => {
    if (!attached) return;
    canvas.focus();
    try { canvas.setPointerCapture(e.pointerId); } catch (_) {}
    const r = canvas.getBoundingClientRect();
    ch.postMessage({
      type: "mouse_btn",
      clientId,
      x: e.clientX - r.left,
      y: e.clientY - r.top,
      btn: e.button,
      pressed: true,
      mods: modsFromEvent(e),
    });
    e.preventDefault();
  });

  canvas.addEventListener("pointerup", (e) => {
    if (!attached) return;
    try { canvas.releasePointerCapture(e.pointerId); } catch (_) {}
    const r = canvas.getBoundingClientRect();
    ch.postMessage({
      type: "mouse_btn",
      clientId,
      x: e.clientX - r.left,
      y: e.clientY - r.top,
      btn: e.button,
      pressed: false,
      mods: modsFromEvent(e),
    });
    e.preventDefault();
  });

  canvas.addEventListener("contextmenu", (e) => e.preventDefault());

  canvas.addEventListener(
    "wheel",
    (e) => {
      if (!attached) return;
      e.preventDefault();
      let dx = e.deltaX;
      let dy = e.deltaY;
      if (e.deltaMode === 1) {
        dx *= 20;
        dy *= 20;
      } else if (e.deltaMode === 2) {
        dx *= window.innerWidth;
        dy *= window.innerHeight;
      }
      ch.postMessage({ type: "wheel", clientId, dx, dy, mods: modsFromEvent(e) });
    },
    { passive: false }
  );

  function forwardKey(e, pressed) {
    if (!attached) return;
    const code = e.code || "";
    if (pressed) {
      if (shouldPassToBrowser(e, sid)) {
        if (code) suppressedCodes.add(code);
        return;
      }
    } else if (code && suppressedCodes.delete(code)) {
      return;
    } else if (shouldPassToBrowser(e, sid)) {
      return;
    }
    e.preventDefault();
    ch.postMessage({
      type: "key",
      clientId,
      code,
      key: e.key || "",
      pressed,
      repeat: e.repeat,
      mods: modsFromEvent(e),
    });
  }

  window.addEventListener("keydown", (e) => forwardKey(e, true));
  window.addEventListener("keyup", (e) => forwardKey(e, false));

  window.addEventListener("paste", (e) => {
    if (!attached) return;
    const text = e.clipboardData ? e.clipboardData.getData("text/plain") : "";
    if (!text) return;
    e.preventDefault();
    ch.postMessage({ type: "paste", clientId, text });
  });

  window.addEventListener("focus", () => {
    if (!attached) return;
    ch.postMessage({ type: "focus", clientId, focused: true });
    if (navigator.clipboard && navigator.clipboard.readText) {
      navigator.clipboard.readText().then((t) => {
        if (t && attached) ch.postMessage({ type: "clipboard", clientId, text: t });
      }).catch(() => {});
    }
  });

  window.addEventListener("blur", () => {
    suppressedCodes.clear();
    if (!attached) return;
    ch.postMessage({ type: "focus", clientId, focused: false });
  });

  window.addEventListener("resize", () => {
    if (!attached) return;
    ch.postMessage({
      type: "resize",
      clientId,
      w: Math.max(320, window.innerWidth),
      h: Math.max(200, window.innerHeight),
    });
  });

  function notifyClosed() {
    dropLock();
    if (attached && !closedByParent) {
      closedByParent = true;
      // Do not call ch.close() immediately after postMessage: Chromium drops
      // queued BroadcastChannel messages if closed synchronously on unload.
      try { ch.postMessage({ type: "close", clientId }); } catch (_) {}
    }
  }
  window.addEventListener("beforeunload", notifyClosed);
  window.addEventListener("pagehide", notifyClosed);
  window.addEventListener("unload", notifyClosed);

  function sendAttach(hasLock) {
    ch.postMessage({
      type: "attach",
      clientId,
      w: Math.max(320, window.innerWidth),
      h: Math.max(200, window.innerHeight),
      hasLock,
    });
  }

  if (typeof navigator !== "undefined" && navigator.locks && navigator.locks.request) {
    const lockName = lockNameFor(sessionId, sid, gen);
    navigator.locks.request(lockName, () => {
      sendAttach(true);
      return new Promise((resolve) => {
        releaseLock = resolve;
      });
    }).catch(() => sendAttach(false));
  } else {
    sendAttach(false);
  }
}

async function start() {
  window.__crystalxAttach = attachChildTab;

  const imports = {
    env: {
      js_now_ms: () => performance.now(),
      js_ws_send: (ptr, len) => {
        if (ws && ws.readyState === WebSocket.OPEN) {
          const copy = new Uint8Array(len);
          copy.set(new Uint8Array(wasm.memory.buffer, ptr, len));
          ws.send(copy);
        }
      },
      js_set_clipboard: (ptr, len) => {
        enqueueHost({ type: "clipboard_write", text: readStr(ptr, len) });
      },
      js_bell: () => playBell(),
      js_surface_open: (sid, titlePtr, titleLen) => {
        enqueueHost({ type: "open", sid, title: readStr(titlePtr, titleLen) || "X11" });
      },
      js_surface_close: (sid) => {
        enqueueHost({ type: "close", sid });
      },
      js_surface_title: (sid, titlePtr, titleLen) => {
        enqueueHost({ type: "title", sid, title: readStr(titlePtr, titleLen) });
      },
      js_surface_cursor: (sid, cssPtr, cssLen) => {
        enqueueHost({ type: "cursor", sid, css: readStr(cssPtr, cssLen) });
      },
      js_surface_focus: (sid) => {
        enqueueHost({ type: "focus", sid });
      },
    },
  };

  let instance;
  try {
    if (WebAssembly.instantiateStreaming) {
      const res = await fetch("/crystalx.wasm");
      if (!res.ok) throw new Error(`HTTP ${res.status} fetching /crystalx.wasm`);
      ({ instance } = await WebAssembly.instantiateStreaming(res, imports));
    } else {
      const res = await fetch("/crystalx.wasm");
      if (!res.ok) throw new Error(`HTTP ${res.status} fetching /crystalx.wasm`);
      const buf = await res.arrayBuffer();
      ({ instance } = await WebAssembly.instantiate(buf, imports));
    }
  } catch (err) {
    setStatus(`Failed to load crystalx.wasm: ${err.message}`, false);
    console.error(err);
    return;
  }

  wasm = instance.exports;
  const scale = getScale();
  wasm.wasm_init(Math.max(320, window.innerWidth), Math.max(200, window.innerHeight), scale);

  bindSurfaceEvents(window, canvas, () => mainSid);

  inlineTermBtn.addEventListener("click", showTerminal);
  inlinePopoutBtn.addEventListener("click", () => {
    if (mainSid === TERM_SURFACE) return;
    const sid = mainSid;
    const title = xTitles.get(sid) || "X11";
    tryOpenChildTab(sid, title, true);
  });
  inlineCloseBtn.addEventListener("click", () => {
    if (mainSid !== TERM_SURFACE && wasm) {
      wasm.wasm_surface_close(mainSid);
      drainHostEvents();
    }
  });

  reconnectBtn.addEventListener("click", () => {
    closeAllChildTabs();
    location.reload();
  });

  window.addEventListener("beforeunload", () => {
    closeAllChildTabs();
  });

  connectWs();
  requestAnimationFrame(renderMainFrame);
}

const params = new URLSearchParams(location.search);
const x11Param = params.get("x11");
if (x11Param !== null) {
  startX11Child(Number(x11Param), params.get("s") || "", Number(params.get("g") || "0"));
} else {
  start();
}
