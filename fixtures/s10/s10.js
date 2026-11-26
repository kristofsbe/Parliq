// S10 browser fixture (06 · Route fixture table). The page reports the field's value
// in document.title, which the S10 runner reads through AX as an independent
// readback: `S10|<kind>|<focus f/->|<commits>|<len16>|<fnv1a32 hex>|<live len16>`.
// One second after the last input event the value is committed (counted, hashed,
// shown below the field) and the field is cleared for the next payload.
(() => {
  const el = document.getElementById("f");
  const kind = el.dataset.kind;
  // FNV-1a over UTF-16 code units; the runner computes the same hash.
  const fnv = (s) => {
    let h = 0x811c9dc5;
    for (let i = 0; i < s.length; i++) {
      h ^= s.charCodeAt(i);
      h = Math.imul(h, 0x01000193) >>> 0;
    }
    return h.toString(16).padStart(8, "0");
  };
  const value = () => (el.isContentEditable ? el.innerText : el.value);
  let n = 0;
  let len = 0;
  let hash = fnv("");
  let timer = 0;
  const title = () => {
    const f = document.hasFocus() && document.activeElement === el ? "f" : "-";
    document.title = `S10|${kind}|${f}|${n}|${len}|${hash}|${value().length}`;
  };
  const commit = () => {
    const v = value();
    len = v.length;
    hash = fnv(v);
    n += 1;
    document.getElementById("last").textContent = v;
    document.getElementById("n").textContent = String(n);
    if (el.isContentEditable) el.textContent = "";
    else el.value = "";
    title();
  };
  el.addEventListener("input", () => {
    clearTimeout(timer);
    timer = setTimeout(commit, 1000);
    title();
  });
  const focus = () => {
    el.focus();
    title();
  };
  window.addEventListener("focus", focus);
  window.addEventListener("load", focus);
  setInterval(title, 100);
  focus();
})();
