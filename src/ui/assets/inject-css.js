// Injects a stylesheet into the document and every shadow root (the HA frontend
// is made of Web Components, which a global style does not reach).
(() => {
  if (window.__haKioskCss) return;
  window.__haKioskCss = true;

  const CSS = /*CSS*/;
  let sheet;
  try { sheet = new CSSStyleSheet(); sheet.replaceSync(CSS); } catch (e) {
    try { window.ipc.postMessage("debug:css not applied: " + e); } catch {}
    return;
  }
  const withSheet = (sheets) => (sheets.includes(sheet) ? sheets : [...sheets, sheet]);

  // Lit (the HA frontend) sets `adoptedStyleSheets` right after `attachShadow`,
  // replacing the list: keep our sheet in every list a shadow root receives.
  try { window.ipc.postMessage("debug:prefers-reduced-motion=" + matchMedia("(prefers-reduced-motion: reduce)").matches + " docOnly=" + CSS.includes("/*doc*/")); } catch {}
  if (CSS.includes("/*doc*/")) { document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet]; return; }
  const proto = ShadowRoot.prototype;
  const desc = Object.getOwnPropertyDescriptor(proto, "adoptedStyleSheets");
  if (desc && desc.set && desc.get) {
    Object.defineProperty(proto, "adoptedStyleSheets", {
      ...desc,
      set(sheets) { desc.set.call(this, withSheet([...sheets])); },
    });
  }
  const adopt = (root) => { try { root.adoptedStyleSheets = withSheet([...root.adoptedStyleSheets]); } catch {} };

  adopt(document);
  const attachShadow = Element.prototype.attachShadow;
  Element.prototype.attachShadow = function (init) {
    const root = attachShadow.call(this, init);
    adopt(root);
    return root;
  };
})();
