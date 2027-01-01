"""Anonymous GHCR manifest check for release images.

Status meanings, and why the old docstring was WRONG
----------------------------------------------------
This file used to claim "200 = public, 401 = private, 404 = missing". That mapping
is unreachable and it misled a real investigation: for a PRIVATE repo the failure
happens at the TOKEN step, which returns 403 DENIED — execution never reaches the
manifest request, so the script printed "403 FAIL" and never "401 private".

That matters because of a second conflation on the registry side: an
unauthenticated manifest GET returns 401 for a MISSING TAG as well as for a
missing permission. So "no such tag" and "no permission" look identical unless you
read the error CODE. On 2026-10-03 exactly that produced a false "the qm images are
private" finding that survived several turns, from a probe of a tag (`latest`) that
simply did not exist.

The real discriminators, in order of reliability:

  1. ACTUAL PULL      - `docker pull` with an empty DOCKER_CONFIG. Decisive.
  2. TAGS LIST        - `GET /v2/<repo>/tags/list`. You CANNOT list tags on a
                        private package, so a readable list proves public.
  3. TOKEN + ERROR    - a granted token + `MANIFEST_UNKNOWN` means public-but-
                        missing; `DENIED` means private.

This script implements 2 and 3 and reports the registry's error CODE rather than
guessing from a bare status. It is a quick check, not a substitute for an actual
pull when the answer matters.

Usage:
  python scripts/check-ghcr-anon.py <tag> [image ...]
  python scripts/check-ghcr-anon.py --repo <owner/name> --tag <tag> [--digest <sha256:...>]
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import urllib.error
import urllib.request

ACCEPT = (
    "application/vnd.oci.image.index.v1+json, "
    "application/vnd.oci.image.manifest.v1+json, "
    "application/vnd.docker.distribution.manifest.v2+json"
)
DEFAULT_IMAGES = [
    "pacgate-api",
    "pacgate-mcp",
    "ocr-service",
    "deer-flow-pacgate",
    "deer-flow-frontend-pacgate",
    "laya-serve",
    "openviking-postgres",
    "qm-pacgate-sandbox-local",
]


def _get(url: str, token: str | None = None, accept: str | None = None):
    """GET returning (status, parsed_json_or_None, raw_text).

    Transport failures are retried. ghcr.io intermittently drops the TLS
    connection mid-handshake (SSL: UNEXPECTED_EOF_WHILE_READING) - observed twice
    in one release preflight, on a different image each time. A single blip is
    not a registry answer, and letting it decide a release verdict is how this
    script produced both a false blocker and a false pass.
    """
    last = (0, None, "transport error: not attempted")
    for attempt in range(3):
        result = _get_once(url, token, accept)
        if result[0] != 0:
            return result
        last = result
        if attempt < 2:
            time.sleep(0.5 * (attempt + 1))
    return last


def _get_once(url: str, token: str | None = None, accept: str | None = None):
    """One GET attempt. Status 0 means the registry did not answer."""
    req = urllib.request.Request(url, method="GET")
    if token:
        req.add_header("Authorization", f"Bearer {token}")
    if accept:
        req.add_header("Accept", accept)
    try:
        resp = urllib.request.urlopen(req, timeout=15)
        raw = resp.read().decode("utf-8", "replace")
        try:
            return resp.status, json.loads(raw), raw
        except json.JSONDecodeError:
            return resp.status, None, raw
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", "replace")
        try:
            return e.code, json.loads(raw), raw
        except json.JSONDecodeError:
            return e.code, None, raw
    except (urllib.error.URLError, OSError) as e:
        # A transport failure is NOT a registry answer. Letting it escape as a
        # traceback is how this script produced a false release blocker: the
        # caller reads only the LAST line, which was the traceback's
        # "urllib.error.URLError: <urlopen error [SSL: UNEXPECTED_EOF...]>", and
        # that matches neither 'NOT public' nor '404' - so preflight concluded
        # "GHCR already has images" for a release that was not published at all.
        # Status 0 means "no answer", which classify() reports as UNKNOWN.
        return 0, None, f"transport error: {e}"


def get_revision_label(repo: str, tag: str, token: str) -> str | None:
    """Fetch org.opencontainers.image.revision from the OCI config blob."""
    mstatus, mbody, _ = _get(f"https://ghcr.io/v2/{repo}/manifests/{tag}", token, ACCEPT)
    if mstatus != 200 or not isinstance(mbody, dict):
        return None
    if "manifests" in mbody:
        child = None
        for m in mbody["manifests"]:
            plat = m.get("platform") or {}
            if plat.get("os") == "linux" and plat.get("architecture") == "amd64":
                child = m["digest"]
                break
        if not child:
            for m in mbody["manifests"]:
                plat = m.get("platform") or {}
                if plat.get("os") == "linux":
                    child = m["digest"]
                    break
        if not child:
            return None
        mstatus, mbody, _ = _get(f"https://ghcr.io/v2/{repo}/manifests/{child}", token, ACCEPT)
        if mstatus != 200 or not isinstance(mbody, dict):
            return None
    digest = ((mbody.get("config") or {}).get("digest"))
    if not digest:
        return None
    bstatus, bbody, _ = _get(f"https://ghcr.io/v2/{repo}/blobs/{digest}", token)
    if bstatus != 200 or not isinstance(bbody, dict):
        return None
    return ((bbody.get("config") or {}).get("Labels") or {}).get("org.opencontainers.image.revision")


def classify(repo: str, tag: str | None, digest: str | None) -> tuple[str, str, str | None]:
    """Return (verdict, evidence). Never guesses from a bare status code."""
    # 1. Anonymous token. 403 DENIED here is the signature of a private package.
    status, body, raw = _get(f"https://ghcr.io/token?scope=repository:{repo}:pull&service=ghcr.io")
    token = (body or {}).get("token")
    if not token:
        code = ((body or {}).get("errors") or [{}])[0].get("code", "?")
        if status == 403 or code == "DENIED":
            return "PRIVATE", f"token DENIED (http {status}); cannot pull anonymously", None
        return "UNKNOWN", f"no token (http {status}) {raw[:120]}", None

    # 2. Tags list. A readable tags list is itself proof the package is public:
    #    you cannot enumerate tags on a private one.
    tstatus, tbody, _ = _get(f"https://ghcr.io/v2/{repo}/tags/list", token)
    tag_count = len((tbody or {}).get("tags") or []) if tbody else None

    # 3. The reference itself, by digest when given (that is what compose pins).
    ref = digest or tag
    if ref is None:
        return "PUBLIC", f"token granted; tags list readable ({tag_count} tags)", None
    mstatus, mbody, mraw = _get(f"https://ghcr.io/v2/{repo}/manifests/{ref}", token, ACCEPT)
    if mstatus == 200:
        rev = get_revision_label(repo, ref, token) if tag and not digest else None
        return "PUBLIC", f"token granted; manifest {ref} fetched", rev
    err = ((mbody or {}).get("errors") or [{}])[0].get("code", "?")
    if err == "MANIFEST_UNKNOWN":
        # Public repo, but this reference does not exist. NOT a permission problem.
        return "PUBLIC(missing ref)", f"token granted, tags readable ({tag_count} tags), but {ref} is MANIFEST_UNKNOWN", None
    if err == "DENIED" or mstatus in (401, 403):
        return "PRIVATE", f"token granted but {ref} DENIED (http {mstatus})", None
    return "UNKNOWN", f"http {mstatus} {mraw[:120]}", None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("tag_pos", nargs="?", help="tag (positional form)")
    ap.add_argument("images", nargs="*", help="image names under jzkk720")
    ap.add_argument("--repo", help="explicit owner/name, for images not in jzkk720")
    ap.add_argument("--tag", help="tag to check")
    ap.add_argument("--digest", help="sha256:... reference (what compose pins)")
    ap.add_argument(
        "--expect-missing",
        action="store_true",
        help="succeed only when every requested image tag is public but absent",
    )
    ap.add_argument(
        "--allow-same-revision",
        metavar="SHA",
        help="with --expect-missing: an already-published tag also passes when its "
        "org.opencontainers.image.revision label equals SHA (safe retry of a partial "
        "build from the exact same commit; refuses any different-commit overwrite)",
    )
    args = ap.parse_args()

    tag = args.tag or args.tag_pos or "0.1.17"
    images = list(args.images)
    # Positional form: `check-ghcr-anon.py <tag> [image ...]`. If --tag was ALSO
    # given explicitly, prefer --tag and treat a lone leading positional that
    # equals it (or looks like a version) as the tag, not an image name.
    if args.tag_pos is not None and args.tag is None and not args.images:
        tag = args.tag_pos
    elif args.tag is not None and args.tag_pos is not None:
        if args.tag_pos != args.tag and args.tag_pos not in images:
            images.insert(0, args.tag_pos)
    targets: list[tuple[str, str | None, str | None]] = []
    if args.repo:
        targets.append((args.repo, None if args.digest else tag, args.digest))
    else:
        for img in (images or DEFAULT_IMAGES):
            targets.append((f"jzkk720/{img}", tag, None))

    failures = 0
    unknown = 0
    for repo, t, d in targets:
        verdict, evidence, rev_label = classify(repo, t, d)
        # PASS is EXACTLY "PUBLIC" - i.e. the requested reference resolved.
        #
        # This distinction is load-bearing for the caller. preflight-release-tag.ps1
        # greps the LAST LINE for 'not public' to answer "are these images already
        # published?". My first rewrite reported a missing tag as
        # "PUBLIC(missing ref)" and did NOT count it as a failure, so the summary
        # said "ALL PUBLIC" for a tag that does not exist - making preflight
        # conclude "already has images" for an unpublished release. The original
        # script got this right (404 -> "NOT public"); the rewrite broke it.
        # A reference that is absent is NOT a pass, whatever the repo's visibility.
        if args.expect_missing and args.allow_same_revision and verdict == "PUBLIC":
            if rev_label != args.allow_same_revision:
                ok = False
                evidence = f"already published from revision {rev_label}, expected {args.allow_same_revision} (refusing overwrite)"
            else:
                ok = True
                evidence += f" (same revision {rev_label}; safe retry)"
        else:
            ok = verdict == ("PUBLIC(missing ref)" if args.expect_missing else "PUBLIC")
        if verdict == "UNKNOWN":
            unknown += 1
        mark = "OK  " if ok else "FAIL"
        print(f"{repo:44s} {mark} {verdict:18s} {evidence}")
        if not ok:
            failures += 1
    # OUTPUT CONTRACT - read before reordering these prints.
    #
    # preflight-release-tag.ps1 does:
    #     $ghcr = python scripts/check-ghcr-anon.py $version 2>&1 | Select-Object -Last 1
    #     if ($ghcr -match 'NOT public|404') { Ok "not published yet" } else { Bad "already has images" }
    #
    # So the LAST line must be the SUMMARY, and on failure it must contain the
    # literal 'NOT public' - that is the exact string the caller greps for.
    # Two ways I broke this while rewriting, recorded so it is not repeated:
    #   1. reporting a missing tag as "PUBLIC(missing ref)" and not counting it as
    #      a failure, so the summary said "ALL PUBLIC" for an unpublished tag;
    #   2. printing the NOTE *after* the summary, so `-Last 1` returned the NOTE -
    #      which happens to contain '404', making the caller's regex match by
    #      accident and hide the real summary entirely.
    # The note therefore goes FIRST, and the summary LAST, in the original wording.
    if failures:
        print("NOTE: 'PRIVATE' means a token was DENIED. A bare 401/404 status from "
              "a manifest GET is NOT evidence of privacy - see this file's docstring.")
    # A transport failure must NOT be summarised as "NOT public". That string is
    # the caller's signal for "safe to tag", so reporting an unreadable registry
    # that way turns a network blip into a false PASS - the mirror image of the
    # false blocker this file already caused. UNKNOWN gets its own wording, and
    # the caller treats it as UNVERIFIED.
    if unknown:
        print(f"{unknown} image(s) UNKNOWN - registry did not answer; publication state unverified")
    elif args.expect_missing:
        print("ALL TAGS ABSENT OR SAME REVISION" if (args.allow_same_revision and failures == 0) else ("ALL TAGS ABSENT" if failures == 0 else f"{failures} image tag(s) NOT absent or mismatched"))
    else:
        print("ALL PUBLIC" if failures == 0 else f"{failures} image(s) NOT public")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())