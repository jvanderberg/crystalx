// SPDX-License-Identifier: MIT
// Zero-dependency browser host for crystalX WebAssembly.
// Each browser tab runs one full-viewport terminal; X11 apps launched from it
// open in their own browser tabs (`/?x11=<sid>&s=<session>`), attaching back
// to the opener tab's WASM X11 server without loading a second WASM module or
// WebSocket. Uses direct same-origin `window.opener` attachment when available
// and falls back seamlessly to `BroadcastChannel` when `window.opener` is null
// or isolated. If the popup blocker intercepts `window.open()`, a bottom-right
// banner offers one-click "Open in tab" or "Show here".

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

function makeSessionId() {
  if (typeof crypto !== "undefined" && crypto.getRandomValues) {
    const b = new Uint8Array(6);
    crypto.getRandomValues(b);
    return Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  }
  return Math.random().toString(16).slice(2, 14);
}

const SESSION_ID = makeSessionId();

let wasm = null;
let ws = null;
let audioCtx = null;

// Surface currently rendered on this browser tab's <canvas> (0 = terminal, or
// an X11 window id when shown inline via "Show here").
let mainSid = TERM_SURFACE;
let termTitle = "crystalX";
const mainCache = { img: null };

// Open X11 child browser tabs:
//   direct mode: { kind: "direct", win, canvas, ctx, img, title, closingFromWasm, w, h }
//   channel mode: { kind: "channel", ch, title, win }
const xTabs = new Map();
// Pending window.open() calls waiting for child tab to attach: sid -> { win, ch, timer }
const pendingOpens = new Map();
// X11 windows not currently in a child tab (popup-blocked or backgrounded from inline): sid -> { title }
const pendingX = new Map();
// All known X11 window titles: sid -> string
const xTitles = new Map();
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

function channelName(sessionId, sid) {
  return `crystalx-${sessionId}-${sid}`;
}

// Per-X11-surface BroadcastChannels kept open for the lifetime of each X11
// window so child tabs can attach or reload even if window.open() returned null.
const xChannels = new Map();

function ensureSurfaceChannel(sid) {
  if (typeof BroadcastChannel === "undefined") return null;
  let ch = xChannels.get(sid);
  if (ch) return ch;
  ch = new BroadcastChannel(channelName(SESSION_ID, sid));
  ch.onmessage = (ev) => {
    const m = ev.data;
    if (!m) return;
    if (m.type === "attach") {
      attachChannelChild(sid, ch, m, null);
    } else {
      handleChannelInput(sid, ch, m);
    }
  };
  xChannels.set(sid, ch);
  return ch;
}

function closeSurfaceChannel(sid) {
  const ch = xChannels.get(sid);
  if (ch) {
    xChannels.delete(sid);
    try { ch.postMessage({ type: "closed" }); } catch (_) {}
    try { ch.close(); } catch (_) {}
  }
}

function clearPendingOpen(sid) {
  const p = pendingOpens.get(sid);
  if (p) {
    clearTimeout(p.timer);
    pendingOpens.delete(sid);
  }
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

function flushChildTab(sid) {
  const entry = xTabs.get(sid);
  if (!entry || !wasm) return;
  if (entry.kind === "direct") {
    if (!entry.win.closed) {
      blitSurface(sid, entry.canvas, entry.ctx, entry);
    }
    return;
  }
  if (entry.kind === "channel") {
    if (!wasm.wasm_surface_render(sid)) return;
    const ptr = wasm.wasm_surface_fb_ptr(sid);
    const w = wasm.wasm_surface_fb_w(sid);
    const h = wasm.wasm_surface_fb_h(sid);
    if (w <= 0 || h <= 0) return;
    const copy = new Uint8ClampedArray(w * h * 4);
    copy.set(new Uint8ClampedArray(wasm.memory.buffer, ptr, w * h * 4));
    try {
      entry.ch.postMessage({ type: "frame", w, h, pixels: copy });
    } catch (_) {}
  }
}

function flushAllChildTabs() {
  for (const sid of xTabs.keys()) {
    flushChildTab(sid);
  }
}

function shouldPassToBrowser(e, sid) {
  const k = (e.key || "").toLowerCase();
  // Let browser handle paste so the native paste event fires cleanly.
  if ((e.metaKey && k === "v") || (e.ctrlKey && e.shiftKey && k === "v")) {
    return true;
  }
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
  const codePtr = wasm.wasm_alloc(codeBytes.length);
  const keyPtr = wasm.wasm_alloc(keyBytes.length);
  new Uint8Array(wasm.memory.buffer, codePtr, codeBytes.length).set(codeBytes);
  new Uint8Array(wasm.memory.buffer, keyPtr, keyBytes.length).set(keyBytes);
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
    wasm.wasm_free(codePtr, codeBytes.length);
    wasm.wasm_free(keyPtr, keyBytes.length);
  }
}

function bindSurfaceEvents(win, cvs, getSid) {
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
    if (shouldPassToBrowser(e, sid)) return;
    e.preventDefault();
    sendWasmKey(sid, e.code, e.key, pressed, e.repeat, modsFromEvent(e));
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
    wasm.wasm_surface_focus(getSid(), 1);
    drainHostEvents();
    if (navigator.clipboard && navigator.clipboard.readText) {
      navigator.clipboard.readText().then((t) => {
        if (t && wasm) {
          withBytes(encoder.encode(t), (ptr, len) => wasm.wasm_clipboard(ptr, len));
          drainHostEvents();
        }
      }).catch(() => {});
    }
  });

  win.addEventListener("blur", () => {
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
    }
    mainCache.img = null;
    updateInlineBar();
  }
}

function closeXTabEntry(sid, entry, notifyChannelClosed = true) {
  if (entry.kind === "direct") {
    entry.closingFromWasm = true;
    try { entry.win.close(); } catch (_) {}
  } else if (entry.kind === "channel") {
    if (entry.pingTimer) {
      clearInterval(entry.pingTimer);
      entry.pingTimer = null;
    }
    if (notifyChannelClosed) {
      closeSurfaceChannel(sid);
    }
    try { if (entry.win && !entry.win.closed) entry.win.close(); } catch (_) {}
  }
  xTabs.delete(sid);
}

function attachChildTab(sid, childWin, childCanvas) {
  if (!wasm || !xTitles.has(sid)) {
    return false;
  }
  clearPendingOpen(sid);
  pendingX.delete(sid);

  const prev = xTabs.get(sid);
  if (prev && (prev.kind !== "direct" || prev.win !== childWin)) {
    closeXTabEntry(sid, prev, false);
  }
  exitInlineIfShowing(sid);
  renderToasts();

  const title = xTitles.get(sid) || "X11";
  childWin.document.title = `${title} — crystalX`;
  const childCtx = childCanvas.getContext("2d", { alpha: false });
  const w = Math.max(320, childWin.innerWidth || window.innerWidth);
  const h = Math.max(200, childWin.innerHeight || window.innerHeight);
  const entry = {
    kind: "direct",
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

  bindSurfaceEvents(childWin, childCanvas, () => sid);

  function onChildClosed() {
    const cur = xTabs.get(sid);
    if (cur !== entry) return;
    xTabs.delete(sid);
    if (!entry.closingFromWasm && wasm) {
      wasm.wasm_surface_close(sid);
      drainHostEvents();
    }
  }
  childWin.addEventListener("pagehide", onChildClosed);
  childWin.addEventListener("unload", onChildClosed);

  wasm.wasm_surface_resize(sid, w, h);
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

function attachChannelChild(sid, ch, msg, popupWin) {
  if (!wasm || !xTitles.has(sid)) {
    try { ch.postMessage({ type: "closed" }); } catch (_) {}
    return;
  }
  const p = pendingOpens.get(sid);
  const winRef = popupWin || (p ? p.win : null);
  clearPendingOpen(sid);
  pendingX.delete(sid);

  const prev = xTabs.get(sid);
  if (prev && (prev.kind !== "channel" || prev.ch !== ch)) {
    closeXTabEntry(sid, prev, false);
  }
  exitInlineIfShowing(sid);
  renderToasts();

  const title = xTitles.get(sid) || "X11";
  const entry = { kind: "channel", ch, title, win: winRef, missedPings: 0, pingTimer: null };
  xTabs.set(sid, entry);

  // Clean up automatically if the child tab closes or crashes without its
  // unload message arriving: use Web Locks in secure contexts, and a lightweight
  // BroadcastChannel ping/pong on plain HTTP (onmessage is unthrottled in
  // background tabs).
  if (msg.hasLock && typeof navigator !== "undefined" && navigator.locks && navigator.locks.request) {
    const lockName = `crystalx-lock-${SESSION_ID}-${sid}`;
    navigator.locks.request(lockName, () => {
      setTimeout(() => {
        if (xTabs.get(sid) === entry) {
          xTabs.delete(sid);
          if (wasm) {
            wasm.wasm_surface_close(sid);
            drainHostEvents();
          }
        }
      }, 250);
    }).catch(() => {});
  } else {
    entry.pingTimer = setInterval(() => {
      if (xTabs.get(sid) !== entry) {
        clearInterval(entry.pingTimer);
        return;
      }
      entry.missedPings += 1;
      if (entry.missedPings > 3) {
        clearInterval(entry.pingTimer);
        xTabs.delete(sid);
        if (wasm) {
          wasm.wasm_surface_close(sid);
          drainHostEvents();
        }
        return;
      }
      try { ch.postMessage({ type: "ping" }); } catch (_) {}
    }, 1500);
  }

  try { ch.postMessage({ type: "attached", title }); } catch (_) {}

  const w = Math.max(320, msg.w || window.innerWidth);
  const h = Math.max(200, msg.h || window.innerHeight);
  wasm.wasm_surface_resize(sid, w, h);
  wasm.wasm_surface_focus(sid, 1);
  drainHostEvents();
  flushChildTab(sid);
}

function handleChannelInput(sid, ch, m) {
  const entry = xTabs.get(sid);
  if (!wasm || !entry || entry.kind !== "channel" || entry.ch !== ch) return;
  entry.missedPings = 0;
  switch (m.type) {
    case "pong":
      return;
    case "mouse_move":
      wasm.wasm_surface_mouse_move(sid, m.x, m.y);
      break;
    case "mouse_btn":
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
      wasm.wasm_surface_focus(sid, m.focused ? 1 : 0);
      break;
    case "resize":
      wasm.wasm_surface_resize(sid, Math.max(320, m.w), Math.max(200, m.h));
      break;
    case "close":
      if (entry.pingTimer) {
        clearInterval(entry.pingTimer);
        entry.pingTimer = null;
      }
      xTabs.delete(sid);
      wasm.wasm_surface_close(sid);
      drainHostEvents();
      return;
  }
  drainHostEvents();
  flushChildTab(sid);
}

function tryOpenChildTab(sid, title, fromUserGesture = false) {
  const existing = xTabs.get(sid);
  if (existing) {
    if (existing.kind === "direct" && !existing.win.closed) {
      existing.win.focus();
      return true;
    }
    if (existing.kind === "channel") {
      try { existing.ch.postMessage({ type: "focus" }); } catch (_) {}
      if (existing.win && !existing.win.closed) existing.win.focus();
      return true;
    }
  }

  // Keep the BroadcastChannel open for the lifetime of this X11 surface so
  // child tabs attach even when window.open() returns null synchronously or
  // the user reloads the child tab.
  ensureSurfaceChannel(sid);
  clearPendingOpen(sid);

  let popupWin = null;
  try {
    popupWin = window.open(`/?x11=${sid}&s=${encodeURIComponent(SESSION_ID)}`, "_blank");
  } catch (_) {
    popupWin = null;
  }

  // Show the fallback toast if no child tab attaches within the grace window
  // (immediately when popups are genuinely blocked, or after graceMs if silent).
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
        closeAllChildTabs();
        pendingX.clear();
        xTitles.clear();
        mainSid = TERM_SURFACE;
        updateInlineBar();
        renderToasts();
        setStatus("Shell exited", true);
        return;
      }
      clearPendingOpen(sid);
      closeSurfaceChannel(sid);
      xTitles.delete(sid);
      pendingX.delete(sid);
      const entry = xTabs.get(sid);
      if (entry) {
        closeXTabEntry(sid, entry, false);
      }
      if (mainSid === sid) {
        mainSid = TERM_SURFACE;
        if (wasm) {
          wasm.wasm_surface_resize(
            TERM_SURFACE,
            Math.max(320, window.innerWidth),
            Math.max(200, window.innerHeight)
          );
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
          try { entry.ch.postMessage({ type: "title", title: label }); } catch (_) {}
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
      if (sid === mainSid) {
        canvas.style.cursor = css;
      } else {
        const entry = xTabs.get(sid);
        if (entry) {
          if (entry.kind === "direct" && !entry.win.closed) {
            entry.canvas.style.cursor = css;
          } else if (entry.kind === "channel") {
            try { entry.ch.postMessage({ type: "cursor", css }); } catch (_) {}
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
          try { entry.ch.postMessage({ type: "focus" }); } catch (_) {}
        }
      }
      break;
    }
  }
}

function showInline(sid) {
  if (mainSid === sid) return;
  clearPendingOpen(sid);
  if (mainSid !== TERM_SURFACE) {
    pendingX.set(mainSid, { title: xTitles.get(mainSid) || "X11" });
  }
  pendingX.delete(sid);
  const old = mainSid;
  mainSid = sid;
  if (wasm) {
    wasm.wasm_surface_focus(old, 0);
    wasm.wasm_surface_resize(sid, Math.max(320, window.innerWidth), Math.max(200, window.innerHeight));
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
  if (wasm) {
    wasm.wasm_surface_focus(prev, 0);
    wasm.wasm_surface_resize(TERM_SURFACE, Math.max(320, window.innerWidth), Math.max(200, window.innerHeight));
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
    // Flush visible child canvases promptly even if the opener tab is backgrounded.
    flushAllChildTabs();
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
      if (mainSid !== TERM_SURFACE) {
        mainSid = TERM_SURFACE;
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
        wasm.wasm_surface_close(sid);
        drainHostEvents();
      }
    }
  }
  blitSurface(mainSid, canvas, ctx, mainCache);
  requestAnimationFrame(renderMainFrame);
}

function startX11Child(sid, sessionId) {
  document.documentElement.style.background = "#0d0f12";
  document.body.style.background = "#0d0f12";
  inlineBar.classList.add("hidden");
  setStatus(null);

  function showClosed() {
    document.title = "crystalX";
    setStatus("X11 window closed", true, "New terminal");
    reconnectBtn.onclick = () => location.replace("/");
  }

  // Fast path: direct same-origin window.opener attach (zero-copy WASM access).
  try {
    if (
      Number.isInteger(sid) &&
      sid > 0 &&
      window.opener &&
      !window.opener.closed &&
      typeof window.opener.__crystalxAttach === "function" &&
      window.opener.__crystalxAttach(sid, window, canvas)
    ) {
      return;
    }
  } catch (_) {}

  // Universal fallback: BroadcastChannel (works even when window.opener is null).
  if (!Number.isInteger(sid) || sid <= 0 || !sessionId || typeof BroadcastChannel === "undefined") {
    showClosed();
    return;
  }

  const ch = new BroadcastChannel(channelName(sessionId, sid));
  const imgCache = { img: null };
  let attached = false;
  let closedByParent = false;

  const attachTimer = setTimeout(() => {
    if (!attached) {
      try { ch.close(); } catch (_) {}
      showClosed();
    }
  }, 1500);

  ch.onmessage = (ev) => {
    const m = ev.data;
    if (!m) return;
    switch (m.type) {
      case "attached":
        attached = true;
        clearTimeout(attachTimer);
        document.title = `${m.title || "X11"} — crystalX`;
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
        try { ch.postMessage({ type: "pong" }); } catch (_) {}
        break;
      case "focus":
        window.focus();
        canvas.focus();
        break;
      case "closed":
        closedByParent = true;
        clearTimeout(attachTimer);
        try { ch.close(); } catch (_) {}
        try { window.close(); } catch (_) {}
        showClosed();
        break;
    }
  };

  canvas.addEventListener("pointermove", (e) => {
    if (!attached) return;
    const r = canvas.getBoundingClientRect();
    ch.postMessage({ type: "mouse_move", x: e.clientX - r.left, y: e.clientY - r.top });
  });

  canvas.addEventListener("pointerdown", (e) => {
    if (!attached) return;
    canvas.focus();
    try { canvas.setPointerCapture(e.pointerId); } catch (_) {}
    const r = canvas.getBoundingClientRect();
    ch.postMessage({
      type: "mouse_btn",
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
      ch.postMessage({ type: "wheel", dx, dy, mods: modsFromEvent(e) });
    },
    { passive: false }
  );

  function forwardKey(e, pressed) {
    if (!attached) return;
    if (shouldPassToBrowser(e, sid)) return;
    e.preventDefault();
    ch.postMessage({
      type: "key",
      code: e.code || "",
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
    ch.postMessage({ type: "paste", text });
  });

  window.addEventListener("focus", () => {
    if (!attached) return;
    ch.postMessage({ type: "focus", focused: true });
    if (navigator.clipboard && navigator.clipboard.readText) {
      navigator.clipboard.readText().then((t) => {
        if (t && attached) ch.postMessage({ type: "clipboard", text: t });
      }).catch(() => {});
    }
  });

  window.addEventListener("blur", () => {
    if (!attached) return;
    ch.postMessage({ type: "focus", focused: false });
  });

  window.addEventListener("resize", () => {
    if (!attached) return;
    ch.postMessage({
      type: "resize",
      w: Math.max(320, window.innerWidth),
      h: Math.max(200, window.innerHeight),
    });
  });

  function notifyClosed() {
    if (attached && !closedByParent) {
      closedByParent = true;
      // Do not call ch.close() immediately after postMessage: Chromium drops
      // queued BroadcastChannel messages if closed synchronously on unload.
      try { ch.postMessage({ type: "close" }); } catch (_) {}
    }
  }
  window.addEventListener("beforeunload", notifyClosed);
  window.addEventListener("pagehide", notifyClosed);
  window.addEventListener("unload", notifyClosed);

  function sendAttach(hasLock) {
    ch.postMessage({
      type: "attach",
      w: Math.max(320, window.innerWidth),
      h: Math.max(200, window.innerHeight),
      hasLock,
    });
  }

  if (typeof navigator !== "undefined" && navigator.locks && navigator.locks.request) {
    const lockName = `crystalx-lock-${sessionId}-${sid}`;
    navigator.locks.request(lockName, () => {
      sendAttach(true);
      return new Promise(() => {});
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
        const text = readStr(ptr, len);
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).catch(() => {});
        }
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
  startX11Child(Number(x11Param), params.get("s") || "");
} else {
  start();
}
