// SPDX-License-Identifier: MIT
// Zero-dependency browser host for crystalX WebAssembly.

const canvas = document.getElementById("screen");
const ctx = canvas.getContext("2d", { alpha: false });
const statusEl = document.getElementById("status");
const statusText = document.getElementById("status-text");
const reconnectBtn = document.getElementById("reconnect");

const encoder = new TextEncoder();
const decoder = new TextDecoder();

let wasm = null;
let ws = null;
let audioCtx = null;

function setStatus(msg, showReconnect = false) {
  if (!msg) {
    statusEl.classList.add("hidden");
    return;
  }
  statusText.textContent = msg;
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
  });

  sock.addEventListener("close", () => {
    if (ws === sock) {
      ws = null;
      if (wasm) wasm.wasm_ws_closed();
      setStatus("Disconnected from device", true);
    }
  });

  sock.addEventListener("error", () => {
    setStatus("Connection error", true);
  });
}

function handleResize() {
  if (!wasm) return;
  const scale = getScale();
  const w = Math.max(320, window.innerWidth);
  const h = Math.max(200, window.innerHeight);
  wasm.wasm_resize(w, h, scale);
}

function renderFrame() {
  if (wasm && wasm.wasm_render()) {
    const ptr = wasm.wasm_fb_ptr();
    const w = wasm.wasm_fb_w();
    const h = wasm.wasm_fb_h();
    if (w > 0 && h > 0) {
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
      }
      const pixels = new Uint8ClampedArray(wasm.memory.buffer, ptr, w * h * 4);
      ctx.putImageData(new ImageData(pixels, w, h), 0, 0);
    }
  }
  requestAnimationFrame(renderFrame);
}

async function start() {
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
      js_set_cursor: (ptr, len) => {
        canvas.style.cursor = readStr(ptr, len);
      },
      js_set_clipboard: (ptr, len) => {
        const text = readStr(ptr, len);
        if (navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).catch(() => {});
        }
      },
      js_set_title: (ptr, len) => {
        document.title = readStr(ptr, len);
      },
      js_bell: () => playBell(),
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

  canvas.addEventListener("pointermove", (e) => {
    const r = canvas.getBoundingClientRect();
    wasm.wasm_mouse_move(e.clientX - r.left, e.clientY - r.top);
  });

  canvas.addEventListener("pointerdown", (e) => {
    canvas.focus();
    try { canvas.setPointerCapture(e.pointerId); } catch (_) {}
    const r = canvas.getBoundingClientRect();
    wasm.wasm_mouse_move(e.clientX - r.left, e.clientY - r.top);
    wasm.wasm_mouse_button(e.button, 1, modsFromEvent(e));
    e.preventDefault();
  });

  canvas.addEventListener("pointerup", (e) => {
    try { canvas.releasePointerCapture(e.pointerId); } catch (_) {}
    const r = canvas.getBoundingClientRect();
    wasm.wasm_mouse_move(e.clientX - r.left, e.clientY - r.top);
    wasm.wasm_mouse_button(e.button, 0, modsFromEvent(e));
    e.preventDefault();
  });

  canvas.addEventListener("contextmenu", (e) => e.preventDefault());

  canvas.addEventListener(
    "wheel",
    (e) => {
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
      wasm.wasm_wheel(dx, dy, modsFromEvent(e));
    },
    { passive: false }
  );

  function sendKey(e, pressed) {
    const mods = modsFromEvent(e);
    // Let browser paste event fire cleanly for Cmd+V or Ctrl+Shift+V
    if (pressed && ((e.metaKey && e.key.toLowerCase() === "v") || (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "v"))) {
      return;
    }
    // Let browser reload (Cmd+R / F5) or DevTools (Cmd+Opt+I / F12) work
    if (e.metaKey && (e.key.toLowerCase() === "r" || (e.altKey && e.key.toLowerCase() === "i"))) {
      return;
    }
    e.preventDefault();
    const codeBytes = encoder.encode(e.code || "");
    const keyBytes = encoder.encode(e.key || "");
    const codePtr = wasm.wasm_alloc(codeBytes.length);
    const keyPtr = wasm.wasm_alloc(keyBytes.length);
    new Uint8Array(wasm.memory.buffer, codePtr, codeBytes.length).set(codeBytes);
    new Uint8Array(wasm.memory.buffer, keyPtr, keyBytes.length).set(keyBytes);
    try {
      wasm.wasm_key(codePtr, codeBytes.length, keyPtr, keyBytes.length, pressed ? 1 : 0, e.repeat ? 1 : 0, mods);
    } finally {
      wasm.wasm_free(codePtr, codeBytes.length);
      wasm.wasm_free(keyPtr, keyBytes.length);
    }
  }

  window.addEventListener("keydown", (e) => sendKey(e, true));
  window.addEventListener("keyup", (e) => sendKey(e, false));

  window.addEventListener("paste", (e) => {
    const text = e.clipboardData ? e.clipboardData.getData("text/plain") : "";
    if (!text) return;
    e.preventDefault();
    withBytes(encoder.encode(text), (ptr, len) => wasm.wasm_paste(ptr, len));
  });

  window.addEventListener("focus", () => {
    wasm.wasm_focus(1);
    if (navigator.clipboard && navigator.clipboard.readText) {
      navigator.clipboard.readText().then((t) => {
        if (t) withBytes(encoder.encode(t), (ptr, len) => wasm.wasm_clipboard(ptr, len));
      }).catch(() => {});
    }
  });
  window.addEventListener("blur", () => wasm.wasm_focus(0));
  window.addEventListener("resize", handleResize);
  reconnectBtn.addEventListener("click", () => {
    if (wasm) {
      // Fresh Wasm instance on reconnect avoids stale remote handles
      location.reload();
    } else {
      connectWs();
    }
  });

  connectWs();
  requestAnimationFrame(renderFrame);
}

start();
