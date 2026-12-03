"""
服务端契约测试：不依赖 pytest，直接 python3 test/test_api.py
会自己拉起 uvicorn 子进程、跑断言、再关掉。
"""
from __future__ import annotations

import json
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PORT = 8011
BASE = f"http://127.0.0.1:{PORT}"

passed = failed = 0


def ok(name, cond, extra=""):
    global passed, failed
    if cond:
        passed += 1
        print(f"  ✓ {name}")
    else:
        failed += 1
        print(f"  ✗ {name}" + (f"  → {extra}" if extra else ""))


def get(path):
    with urllib.request.urlopen(BASE + path, timeout=10) as r:
        return r.status, r.read().decode("utf-8")


def stream(path, timeout=10):
    """读 SSE 流，返回 [(event_type, payload_dict)]"""
    events = []
    with urllib.request.urlopen(BASE + path, timeout=timeout) as r:
        ctype = r.headers.get("Content-Type", "")
        assert "text/event-stream" in ctype, ctype
        cur_type = None
        for raw in r:
            line = raw.decode("utf-8").rstrip("\n")
            if line.startswith("event:"):
                cur_type = line[6:].strip()
            elif line.startswith("data:"):
                payload = json.loads(line[5:].strip())
                events.append((cur_type or payload.get("type"), payload))
    return events


def wait_up(timeout=20):
    t0 = time.time()
    while time.time() - t0 < timeout:
        try:
            get("/health")
            return True
        except Exception:
            time.sleep(0.2)
    return False


def main():
    print("\n启动服务…")
    proc = subprocess.Popen(
        [sys.executable, "-m", "uvicorn", "server.app:app",
         "--host", "127.0.0.1", "--port", str(PORT), "--log-level", "warning"],
        cwd=str(ROOT),
    )
    try:
        if not wait_up():
            print("服务未启动，终止")
            return 1

        print("\n[1] 基础端点")
        st, body = get("/health")
        h = json.loads(body)
        ok("GET /health 200", st == 200)
        ok("health.ok = true", h.get("ok") is True)
        ok("matters 数量 = 3", len(h.get("matters", [])) == 3, h.get("matters"))

        st, body = get("/api/matters")
        items = json.loads(body)["items"]
        ok("GET /api/matters 返回 3 条", len(items) == 3)
        ok("含 Litigation/Compliance/Fund",
           {i["series"] for i in items} == {"Litigation", "Compliance", "Fund"})

        st, body = get("/api/matters/PAC-2026-0417")
        m = json.loads(body)
        ok("matter 详情标题正确", "竞业限制" in m["title"])
        ok("风险项 2 条", len(m["riskFlags"]) == 2)

        try:
            get("/api/matters/NOPE")
            ok("未知 matter 返回 404", False)
        except urllib.error.HTTPError as e:
            ok("未知 matter 返回 404", e.code == 404, e.code)

        print("\n[2] OpenUI 端点")
        st, body = get("/api/openui/PAC-2026-0417")
        src = json.loads(body)["source"]
        ok("OpenUI 源非空", len(src) > 100)
        ok("包含 root = Card", src.startswith("root = Card("))
        ok("包含 Flag 组件", "Flag(" in src)
        ok("包含 Table 组件", "Table(" in src)
        ok("sanitized tone 正确", "tone='success'" in src)

        st, body = get("/api/openui/PAC-2026-0633")
        src2 = json.loads(body)["source"]
        ok("pending matter → tone warning", "tone='warning'" in src2)

        print("\n[3] AG-UI 事件流 (GET /agui/run)")
        evs = stream("/agui/run?matterId=PAC-2026-0417")
        types = [t for t, _ in evs]
        ok("首帧 RUN_STARTED", types[0] == "RUN_STARTED", types[:3])
        ok("末帧 RUN_FINISHED", types[-1] == "RUN_FINISHED", types[-3:])
        ok("有 STATE_SNAPSHOT", "STATE_SNAPSHOT" in types)
        ok("有 STATE_DELTA", "STATE_DELTA" in types)
        ok("有 STEP_STARTED/FINISHED 配对",
           types.count("STEP_STARTED") == types.count("STEP_FINISHED") == 2,
           (types.count("STEP_STARTED"), types.count("STEP_FINISHED")))
        ok("有 TOOL_CALL_START", types.count("TOOL_CALL_START") == 2)
        ok("有 TEXT_MESSAGE_CONTENT 多帧", types.count("TEXT_MESSAGE_CONTENT") >= 4,
           types.count("TEXT_MESSAGE_CONTENT"))
        ok("有 CUSTOM(openui)", any(t == "CUSTOM" and p.get("name") == "openui"
                                   for t, p in evs))

        print("\n[4] 事件顺序契约")
        seq = ["RUN_STARTED", "STATE_SNAPSHOT", "STEP_STARTED", "TOOL_CALL_START",
               "TOOL_CALL_ARGS", "TOOL_CALL_END", "TOOL_CALL_RESULT", "STATE_DELTA",
               "STEP_FINISHED", "TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT",
               "TEXT_MESSAGE_END", "CUSTOM", "RUN_FINISHED"]
        idx, last, ordered = {}, -1, True
        for i, t in enumerate(types):
            if t not in idx:
                idx[t] = i
        for t in seq:
            if t not in idx or idx[t] < last:
                ordered = False
                break
            last = idx[t]
        ok("关键事件相对顺序正确", ordered, {t: idx.get(t) for t in seq})

        print("\n[5] 状态补丁可还原")
        snapshot, deltas = {}, []
        for t, p in evs:
            if t == "STATE_SNAPSHOT":
                snapshot = p["snapshot"]
            elif t == "STATE_DELTA":
                deltas.extend(p["delta"])
        ok("快照初始 matter = null", snapshot.get("matter") is None)
        final_stage = "done"
        ok("末态 stage 应为 done（由最后一帧 delta 决定）",
           any(d.get("path") == "/stage" and d.get("value") == final_stage for d in deltas))
        ok("toolLog 追加了 2 次工具调用",
           sum(1 for d in deltas if d.get("path") == "/toolLog/-") == 2)

        print("\n[6] 错误路径")
        evs = stream("/agui/run?matterId=NOT-EXIST")
        types = [t for t, _ in evs]
        ok("未知 matter 触发 RUN_ERROR", "RUN_ERROR" in types, types)
        ok("仍然以 RUN_FINISHED 收尾", types[-1] == "RUN_FINISHED")

        print("\n[7] 静态页面")
        st, body = get("/")
        ok("GET / 返回 HTML", "<!doctype html>" in body.lower())
        ok("页面引用 agui-client.js", "agui-client.js" in body)
        ok("页面引用 openui.js", "openui.js" in body)

    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()

    print(f"\n结果: {passed} 通过, {failed} 失败\n")
    return 1 if failed else 0


if __name__ == "__main__":
    import urllib.error  # noqa: F401  (供 except 使用)
    sys.exit(main())
