# DEFECT: the qm sign-in page returns 403 and, once that is fixed, the app loads to a blank screen

**Status:** fixed 2026-12-03 (mounts + shim, both verified in a real browser)
**Severity:** CRITICAL for the qm co-work lane - the front door is unreachable over plain HTTP
**Surface:** `deploy/qm-pacgate/compose.qm.yaml`, `deploy/qm-pacgate/patch/auth-server.ts`,
`deploy/qm-pacgate/patch/auth-pages.ts`, `deploy/qm-pacgate/patch/portal-index.ts`,
`deploy/qm-pacgate/patch/web-index.html`, `deploy/qm-pacgate/patch/qm-secure-context-shim.js`,
`scripts/audit-qm-bootstrap.ps1` §3e
**Verified:** 2026-12-03, on this machine (`qm-pacgate-core` 0.1.20), end to end with headless Chromium

## Symptom

Opening `http://cubecloud01:8182/` and submitting the password sign-in form produced:

```
HTTP 403
{"error":"forbidden","message":"cross-origin request refused"}
```

After that was fixed, the page loaded but rendered nothing - a blank `<div id="app">` - with
`Uncaught TypeError: crypto.randomUUID is not a function` in the console.

Both were reported as "qm won't log in". They are two separate defects with one root cause:
the app is served over plain HTTP on a hostname that is not a loopback address, so the browser
refuses to treat the origin as secure and refuses to send an `Origin` it trusts.

## Root cause, in the order it was established

**1. The 403 is an origin mismatch, not an expired session or bad credential.**
`POST /idp/authorize` is the broker endpoint the sign-in form posts to. qm's portal runs
`sameOriginRequest` (`/app/plugins/portal/src/index.ts`) on every mutating `/idp/*` request and
compares the request's `Origin` header to the single configured `PUBLIC_WEB_URL` - here
`http://cubecloud01:8182`. It does not compare host-with-port against a list; it is an exact
string compare against one origin.

The request from the sign-in form carried **no `Origin` header at all**, because the broker's
sign-in page sets `Referrer-Policy: no-referrer` (and `<meta name="referrer" content="no-referrer">`),
and browsers omit `Origin` on POSTs when the referrer policy strips it - actually the header was
`Origin: null` in the raw request trace, which fails the exact-match test.

Measured at `chassis/src/http.ts:112` (`originOf`) and the portal's guard. The response body is
exactly the string reported by the user.

**2. The blank page is `crypto.randomUUID()` in insecure contexts.**
The qm web bundle calls `crypto.randomUUID()` at module scope and during first render. Per the
HTML spec, `crypto.randomUUID` is only exposed in **secure contexts**. `http://cubecloud01:8182`
is not one (non-loopback host, no TLS). `crypto.getRandomValues` *is* available. The bundle
crashes before React mounts, leaving `<div id="app">` empty.

Both are one root cause: **the deployment is HTTP-only on a non-loopback host**, and nothing in
the stack said so out loud.

## What was fixed

- `patch/auth-server.ts`, `patch/auth-pages.ts`, `patch/portal-index.ts`: `Referrer-Policy`
  changed `no-referrer` → `same-origin`. `same-origin` keeps the guarantee that matters
  (the browser sends no referrer cross-origin) while still sending `Origin` on same-origin
  POSTs, which is what the origin guard needs. Mounted read-only over the container paths.
- `patch/qm-secure-context-shim.js`: ~20-line shim that defines `crypto.randomUUID` on top of
  `crypto.getRandomValues` **only if the browser has not already provided it**. It is a no-op
  in secure contexts and in every browser that implements the API.
- `patch/web-index.html`: the built `index.html` with one `<script src="/assets/qm-secure-context-shim.js">`
  tag added before the module entry point. The assets are served by the same origin, so the
  existing `script-src 'self' 'wasm-unsafe-eval'` CSP is satisfied without changing the CSP.
- `compose.qm.yaml`: mounts all five patches. `scripts/audit-qm-bootstrap.ps1` §3e asserts each
  mount and file exists and that `index.html` actually references the shim.
- `scripts/audit-qm-bootstrap.ps1`: new §3e ("qm front door is patched and mounted"), 11 checks,
  all passing. With the current installer guards included, the full audit result is
  `51 of 51 checks passed`.

## What it does NOT fix, and what to do about it

Serving qm over plain HTTP on a non-loopback host is still wrong for a LAN deployment:

* Any machine on that LAN can observe the session cookie in transit (it is `HttpOnly` but not
  `Secure`), and the password form is not protected in transit.
* The shim is a workaround for a spec limitation, not a security property. It is safe (it only
  derives a UUID, weakening nothing) but it is not a substitute for TLS.

The durable fix is to put a real HTTPS endpoint in front of `:8182` - either terminate TLS at a
reverse proxy on the AIPC (self-signed for LAN use, or a properly issued cert) or give the AIPC
a name the browser accepts as secure. That is an infrastructure decision (cert issuance, hostname,
renewal) and is deliberately not folded into this change. When TLS exists, set `QM_PUBLIC_URL` to
`https://<host>:8182`, drop the shim mounts, and the §3e checks will need updating.

## Reproducing / verifying

```
# 403 reproduced / fixed
curl -i -X POST http://cubecloud01:8182/idp/authorize -d "method=password&email=x&password=y"
#   before: {"error":"forbidden","message":"cross-origin request refused"}
#   after:  302 to /auth/callback (invalid credentials but *reachable*)

pwsh -NoProfile -File scripts\audit-qm-bootstrap.ps1   # §3e: 11 checks
```

End-to-end, in a real browser (Playwright): load the page, submit the sign-in form, observe
`/idp/authorize` → 302 → `/auth/callback` → 302 → `/` with `QM · Web` rendered and no console
errors except the expected `personas_disabled` / composio 403s.

## Regenerating the patches when the qm pin moves

```
docker cp qm-pacgate-core:/app/plugins/auth/src/server.ts deploy/qm-pacgate/patch/auth-server.ts
docker cp qm-pacgate-core:/app/plugins/auth/src/pages.ts  deploy/qm-pacgate/patch/auth-pages.ts
docker cp qm-pacgate-core:/app/plugins/portal/src/index.ts deploy/qm-pacgate/patch/portal-index.ts
docker cp qm-pacgate-core:/app/plugins/web-ui/dist-web/index.html deploy/qm-pacgate/patch/web-index.html
# then re-apply:
#   auth-server.ts / auth-pages.ts / portal-index.ts : referrer-policy no-referrer -> same-origin
#   web-index.html                                   : re-add the shim <script> tag
#   qm-secure-context-shim.js                         : unchanged
```

`audit-qm-bootstrap.ps1` §3e fails if the mount or the `<script>` reference is lost.
