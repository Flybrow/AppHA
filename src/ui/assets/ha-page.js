// Runs at the start of every Home Assistant page (top frame).
(() => {
  if (location.origin !== /*ORIGIN*/ || window.__haKioskPage) return;
  window.__haKioskPage = true;

  // 1. No service worker. HA's serves /local and /hacsfiles (custom cards,
  // card-mod, themes) "stale-while-revalidate": after a restart the kiosk showed
  // the previous version of those files until a second reload. It also costs a
  // worker in RAM. Hidden before HA's code runs so it is never registered again;
  // one left by an older version is removed with its caches, then the page
  // reloads once to drop what it served.
  const sw = navigator.serviceWorker;
  if (sw) {
    try { delete Navigator.prototype.serviceWorker; } catch {}
    const controlled = !!sw.controller;
    sw.getRegistrations()
      .then((regs) => Promise.all(regs.map((r) => r.unregister())))
      .then(() => window.caches && caches.keys().then((keys) => Promise.all(keys.map((k) => caches.delete(k)))))
      .then(() => { if (controlled) location.reload(); })
      .catch(() => {});
  }

  // 2. An error page instead of HA (proxy 502, HA still starting): a TCP check
  // sees HA as up, so nothing else would ever reload it. Retried, slower each time.
  const APP = "home-assistant, ha-authorize, ha-onboarding";
  const KEY = "haKioskRetries";
  const storage = (() => { try { return window.sessionStorage; } catch { return null; } })();
  const retries = Number(storage?.getItem(KEY)) || 0;
  const delay = Math.min(30000 * 2 ** retries, 600000);
  setTimeout(() => {
    if (document.querySelector(APP)) return storage?.removeItem(KEY);
    storage?.setItem(KEY, String(retries + 1));
    try { window.ipc.postMessage("stuck"); } catch {}
    location.reload();
  }, delay);
})();
