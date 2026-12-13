// Opens the settings: 5 taps within 3 s in the top-left corner, or F10 / Ctrl+,
// Runs in every frame: a tap inside a frame (webpage card, add-on panel) is
// passed up to the top page with its position translated, frame by frame.
(() => {
  if (window.__haKioskGesture) return;
  window.__haKioskGesture = true;

  const ZONE = 80, TAPS = 5, WINDOW_MS = 3000;
  const isTop = window === window.top;
  const up = (msg) => { try { window.parent.postMessage(msg, "*"); } catch {} };
  const open = () => (isTop ? window.ipc.postMessage("settings") : up({ haKioskOpen: true }));

  let taps = [];
  const tap = (x, y) => {
    if (!isTop) return up({ haKioskTap: [x, y] });
    if (x > ZONE || y > ZONE) return;
    const now = Date.now();
    taps = taps.filter((t) => now - t < WINDOW_MS);
    taps.push(now);
    if (taps.length >= TAPS) { taps = []; open(); }
  };

  // The <iframe> showing `source`, shadow roots included (HA panels).
  const frameOf = (source, root = document) => {
    for (const el of root.querySelectorAll("*")) {
      if (el.tagName === "IFRAME" && el.contentWindow === source) return el;
      const found = el.shadowRoot && frameOf(source, el.shadowRoot);
      if (found) return found;
    }
    return null;
  };

  window.addEventListener("pointerdown", (e) => tap(e.clientX, e.clientY), true);
  window.addEventListener("message", (e) => {
    const data = e.data;
    if (!data || e.source === window) return;
    if (data.haKioskOpen === true) return open();
    if (!Array.isArray(data.haKioskTap)) return;
    const frame = frameOf(e.source);
    if (!frame) return;
    const r = frame.getBoundingClientRect();
    tap(data.haKioskTap[0] + r.left + frame.clientLeft, data.haKioskTap[1] + r.top + frame.clientTop);
  });

  window.addEventListener("keydown", (e) => {
    if (e.key === "F10" || (e.ctrlKey && e.key === ",")) { e.preventDefault(); open(); }
  }, true);
})();
