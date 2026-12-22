// Pacgate: the web app assumes a secure context (crypto.randomUUID is called
// at module scope and on first render). When QM_PUBLIC_URL is plain http:// on a
// non-loopback host, browsers do not classify the origin as secure, so
// crypto.randomUUID is undefined and boot dies with
// "TypeError: crypto.randomUUID is not a function".
// getRandomValues IS available in insecure contexts, so derive a v4 UUID from it.
// This does not weaken any other guarantee: same-origin POSTs are still gated by the
// portal origin check, and the session cookie is httpOnly regardless.
(function () {
  if (typeof crypto === "undefined" || typeof crypto.getRandomValues !== "function") return;
  if (typeof crypto.randomUUID === "function") return;
  crypto.randomUUID = function randomUUID() {
    var b = new Uint8Array(16);
    crypto.getRandomValues(b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    var h = [];
    for (var i = 0; i < 256; i++) h.push((i + 0x100).toString(16).substr(1));
    return h[b[0]] + h[b[1]] + h[b[2]] + h[b[3]] + "-" + h[b[4]] + h[b[5]] + "-" + h[b[6]] + h[b[7]] + "-" + h[b[8]] + h[b[9]] + "-" + h[b[10]] + h[b[11]] + h[b[12]] + h[b[13]] + h[b[14]] + h[b[15]];
  };
})();