"""打包前冒烟：补 test_api.py 没覆盖的传输层细节。

覆盖 SSE 响应头、POST 三种传参路径、静态资源 MIME、index.html 是否全相对路径、
并发 run 的 threadId/runId 独立性。

用法（服务已在 8013 起着）：
    python3 test/smoke.py
"""
import json
import re
import sys
import urllib.request
import urllib.error

BASE = (sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8013").rstrip("/") + "/"


def call(path, data=None, ctype=None):
    req = urllib.request.Request(BASE + path, data=data)
    if ctype:
        req.add_header("Content-Type", ctype)
    r = urllib.request.urlopen(req, timeout=30)
    return r, r.read().decode()


def events(path, data=None, ctype=None):
    r, raw = call(path, data, ctype)
    evs = [json.loads(l[5:].strip()) for l in raw.splitlines() if l.startswith("data:")]
    return r, evs


print("=== 1. 各场景事件条数 ===")
for m in ["PAC-2026-0417", "PAC-2026-0512", "PAC-2026-0633"]:
    r, evs = events("agui/run?matterId=" + m)
    types = [e["type"] for e in evs]
    custom = [e for e in evs if e["type"] == "CUSTOM"]
    print(f"  {m}: {len(evs)} 条 | CUSTOM {len(custom)} 个 | 末条 {types[-1]}")
    print(f"     ct={r.headers.get('content-type')}")
    print(f"     cache-control={r.headers.get('cache-control')!r} x-accel-buffering={r.headers.get('x-accel-buffering')!r}")

print("\n=== 2. POST 形态 ===")
body = json.dumps({"matterId": "PAC-2026-0633", "messages": []}).encode()
r, evs = events("agui/run", body, "application/json")
print("  matterId 直传 ->", len(evs), "条,", evs[-1]["type"])
body = json.dumps({"messages": [{"role": "user", "content": "帮我看下 PAC-2026-0512"}]}).encode()
r, evs = events("agui/run", body, "application/json")
src = [e for e in evs if e["type"] == "CUSTOM"][0]["value"]["source"]
print("  从 messages 提取 ->", "0512" in src and "命中 0512" or "未命中")
body = json.dumps({"messages": []}).encode()
r, evs = events("agui/run", body, "application/json")
src = [e for e in evs if e["type"] == "CUSTOM"][0]["value"]["source"]
print("  空 body 回落 ->", "0417" in src and "回落 0417" or "未回落")

print("\n=== 3. 静态资源 ===")
for p in ["", "openui.js", "agui-client.js", "style.css", "favicon.ico"]:
    try:
        r, txt = call(p)
        print(f"  {('/' + p):18s} {r.status} {r.headers.get('content-type','?').split(';')[0]:26s} {len(txt):>7}B")
    except urllib.error.HTTPError as e:
        print(f"  {('/' + p):18s} {e.code}")

print("\n=== 4. index.html 引用是否为相对路径 ===")
r, html = call("")
for m in re.findall(r'(?:src|href)="([^"]+)"', html):
    print("  ", m, "->", "相对" if not m.startswith("/") and "://" not in m else "绝对/CDN")

print("\n=== 5. 并发两次 run 的 threadId 是否独立 ===")
import concurrent.futures
def one(i):
    b = json.dumps({"matterId": "PAC-2026-0417", "messages": []}).encode()
    r, evs = events("agui/run", b, "application/json")
    s = [e for e in evs if e["type"] == "RUN_STARTED"][0]
    return s["threadId"], s["runId"]
with concurrent.futures.ThreadPoolExecutor(2) as ex:
    res = list(ex.map(one, [0, 1]))
for t, ru in res:
    print("  ", t, ru)
print("   threadId 唯一:", res[0][0] != res[1][0], "| runId 唯一:", res[0][1] != res[1][1])
