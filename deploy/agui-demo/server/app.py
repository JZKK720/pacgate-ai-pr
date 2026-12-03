"""
pacgate AG-UI demo server
=========================
一个最小但完整的 AG-UI 事件发射器，场景是 pacgate 的 Matter 卡片。

设计要点
--------
1. 严格按 AG-UI 事件模型发事件（RUN_* / STEP_* / TEXT_MESSAGE_* /
   TOOL_CALL_* / STATE_SNAPSHOT / STATE_DELTA / CUSTOM）。
2. 传输层用 SSE（text/event-stream），每帧 `event: <TYPE>` + `data: <json>`。
3. 事件的语义是"前端可以直接映射成组件"：
   - STATE_DELTA 用 RFC 6902 JSON Patch，前端自己 apply。
   - 最后一帧 CUSTOM(name="openui") 携带 OpenUI Lang 文本，
     前端用 OpenUI parser 编译成组件树 —— 这就是两套协议的交汇点。
4. 不依赖任何云服务，纯本地。

运行:
    cd pacgate-agui-demo
    python3 -m uvicorn server.app:app --host 0.0.0.0 --port 8010
然后浏览器打开 http://127.0.0.1:8010/
"""

from __future__ import annotations

import asyncio
import json
import time
import uuid
from typing import Any, AsyncIterator

from fastapi import FastAPI, Request
from fastapi.middleware.cors import CORSMiddleware
from fastapi.responses import StreamingResponse, JSONResponse
from fastapi.staticfiles import StaticFiles
from pathlib import Path

APP_VERSION = "0.1.0"
AGUI_PROTOCOL = "ag-ui/0.x (SSE transport)"

# --------------------------------------------------------------------------
# 演示数据：三个 Matter（诉讼 / 合规 / 基金），字段刻意贴近 pacgate 真实模型
# --------------------------------------------------------------------------

MATTERS: dict[str, dict[str, Any]] = {
    "PAC-2026-0417": {
        "matterId": "PAC-2026-0417",
        "title": "某某科技 诉 前员工 竞业限制纠纷",
        "series": "Litigation",
        "level": "L5",
        "status": "active",
        "client": "某某科技有限公司",
        "counterparty": "前员工 Z 某",
        "amount": "¥ 12,400,000",
        "court": "上海市浦东新区人民法院",
        "filingDate": "2026-09-18",
        "owner": "诉讼组 · 陈律师",
        "sanitization": "sanitized",
        "documents": 47,
        "entities": {"person": 12, "org": 9, "amount": 5},
        "riskFlags": [
            {"code": "R-07", "label": "管辖异议风险", "severity": "medium"},
            {"code": "R-12", "label": "证据链缺环", "severity": "high"},
        ],
        "timeline": [
            {"date": "2026-09-18", "event": "立案受理"},
            {"date": "2026-10-11", "event": "被告提出管辖异议"},
            {"date": "2026-11-03", "event": "管辖异议裁定驳回"},
        ],
        "kbHits": [
            {"doc": "竞业限制协议_2024.pdf", "score": 0.91, "clause": "第 7 条 违约金"},
            {"doc": "员工手册_v3.docx", "score": 0.84, "clause": "第 12 章 保密义务"},
            {"doc": "同类判决_(2025)沪0115民初8842号", "score": 0.79, "clause": "裁判要旨"},
        ],
    },
    "PAC-2026-0512": {
        "matterId": "PAC-2026-0512",
        "title": "集团 GDPR / PIPL 双轨合规体检",
        "series": "Compliance",
        "level": "L6",
        "status": "active",
        "client": "集团法务中心",
        "counterparty": "—",
        "amount": "—",
        "court": "—",
        "filingDate": "2026-10-02",
        "owner": "合规组 · 林律师",
        "sanitization": "sanitized",
        "documents": 128,
        "entities": {"person": 41, "org": 22, "amount": 0},
        "riskFlags": [
            {"code": "C-03", "label": "跨境传输未签 SCC", "severity": "high"},
            {"code": "C-08", "label": "DPIA 缺失", "severity": "medium"},
        ],
        "timeline": [
            {"date": "2026-10-02", "event": "项目启动"},
            {"date": "2026-10-28", "event": "数据映射完成"},
            {"date": "2026-11-20", "event": "差距分析初稿"},
        ],
        "kbHits": [
            {"doc": "GDPR_Art44_跨境传输指引.md", "score": 0.93, "clause": "第 V 章"},
            {"doc": "PIPL_第38条_解读.pdf", "score": 0.88, "clause": "标准合同"},
        ],
    },
    "PAC-2026-0633": {
        "matterId": "PAC-2026-0633",
        "title": "QFLP 基金二期 设立与备案",
        "series": "Fund",
        "level": "L5",
        "status": "pending",
        "client": "某某资本管理有限公司",
        "counterparty": "—",
        "amount": "$ 80,000,000",
        "court": "—",
        "filingDate": "2026-11-05",
        "owner": "基金组 · 吴律师",
        "sanitization": "pending",
        "documents": 31,
        "entities": {"person": 8, "org": 14, "amount": 6},
        "riskFlags": [
            {"code": "F-02", "label": "境外 LP 适格性待核", "severity": "medium"},
        ],
        "timeline": [
            {"date": "2026-11-05", "event": "项目立项"},
            {"date": "2026-11-26", "event": "架构方案定稿"},
        ],
        "kbHits": [
            {"doc": "QFLP试点办法_2025修订.pdf", "score": 0.90, "clause": "第 9 条"},
        ],
    },
}

DEFAULT_MATTER = "PAC-2026-0417"


# --------------------------------------------------------------------------
# AG-UI 事件构造器
# --------------------------------------------------------------------------

def ev(type_: str, **fields: Any) -> dict[str, Any]:
    """构造一个 AG-UI 事件。所有事件都带 type 与 timestamp。"""
    payload = {"type": type_, "timestamp": int(time.time() * 1000)}
    payload.update(fields)
    return payload


def sse(event: dict[str, Any]) -> str:
    """把事件编码成 SSE 帧。event 名用 type，data 是完整 JSON。"""
    return f"event: {event['type']}\ndata: {json.dumps(event, ensure_ascii=False)}\n\n"


# --------------------------------------------------------------------------
# 场景脚本：一次 matter 卡片 run 的完整事件序列
# --------------------------------------------------------------------------

async def matter_run_events(matter_id: str, thread_id: str, run_id: str) -> AsyncIterator[str]:
    matter = MATTERS.get(matter_id)
    yield sse(ev("RUN_STARTED", threadId=thread_id, runId=run_id))

    if matter is None:
        yield sse(ev("RUN_ERROR", message=f"matter not found: {matter_id}",
                      code="MATTER_NOT_FOUND"))
        yield sse(ev("RUN_FINISHED", threadId=thread_id, runId=run_id, result=None))
        return

    # --- 初始状态快照：前端拿它初始化 store ---
    yield sse(ev("STATE_SNAPSHOT", snapshot={
        "matter": None,
        "stage": "idle",
        "sanitizationGate": "pending",
        "toolLog": [],
    }))
    await asyncio.sleep(0.25)

    # --- Step 1: 解析 matter ---
    yield sse(ev("STEP_STARTED", stepName="resolve_matter"))
    yield sse(ev("TOOL_CALL_START", toolCallId="tc-1",
                  toolCallName="pacgate_read_memory", parentMessageId=None))
    yield sse(ev("TOOL_CALL_ARGS", toolCallId="tc-1",
                  delta=json.dumps({"matterId": matter_id}, ensure_ascii=False)))
    await asyncio.sleep(0.3)
    yield sse(ev("TOOL_CALL_END", toolCallId="tc-1"))
    yield sse(ev("TOOL_CALL_RESULT", messageId="msg-tool-1", toolCallId="tc-1",
                  role="tool", content=json.dumps(
                      {"ok": True, "matterId": matter_id,
                       "documents": matter["documents"]}, ensure_ascii=False)))
    yield sse(ev("STATE_DELTA", delta=[
        {"op": "replace", "path": "/matter", "value": matter},
        {"op": "replace", "path": "/stage", "value": "resolved"},
        {"op": "replace", "path": "/sanitizationGate", "value": matter["sanitization"]},
        {"op": "add", "path": "/toolLog/-",
         "value": {"tool": "pacgate_read_memory", "ok": True, "ms": 312}},
    ]))
    yield sse(ev("STEP_FINISHED", stepName="resolve_matter"))
    await asyncio.sleep(0.2)

    # --- Step 2: 知识库检索 ---
    yield sse(ev("STEP_STARTED", stepName="kb_search"))
    yield sse(ev("TOOL_CALL_START", toolCallId="tc-2",
                  toolCallName="pacgate_kb_search", parentMessageId=None))
    yield sse(ev("TOOL_CALL_ARGS", toolCallId="tc-2",
                  delta=json.dumps({"query": matter["title"], "topK": 3},
                                   ensure_ascii=False)))
    await asyncio.sleep(0.45)
    yield sse(ev("TOOL_CALL_END", toolCallId="tc-2"))
    yield sse(ev("TOOL_CALL_RESULT", messageId="msg-tool-2", toolCallId="tc-2",
                  role="tool", content=json.dumps(
                      {"hits": matter["kbHits"]}, ensure_ascii=False)))
    yield sse(ev("STATE_DELTA", delta=[
        {"op": "add", "path": "/matter/kbHits", "value": matter["kbHits"]},
        {"op": "replace", "path": "/stage", "value": "retrieved"},
        {"op": "add", "path": "/toolLog/-",
         "value": {"tool": "pacgate_kb_search", "ok": True, "ms": 468}},
    ]))
    yield sse(ev("STEP_FINISHED", stepName="kb_search"))
    await asyncio.sleep(0.2)

    # --- Step 3: 文本流式输出（这是普通聊天气泡的来源） ---
    yield sse(ev("TEXT_MESSAGE_START", messageId="msg-1", role="assistant"))
    for chunk in _summary_chunks(matter):
        yield sse(ev("TEXT_MESSAGE_CONTENT", messageId="msg-1", delta=chunk))
        await asyncio.sleep(0.06)
    yield sse(ev("TEXT_MESSAGE_END", messageId="msg-1"))

    # --- Step 4: CUSTOM 事件携带 OpenUI Lang（协议交汇点） ---
    openui_src = render_openui_matter(matter)
    yield sse(ev("CUSTOM", name="openui", value={"source": openui_src}))
    yield sse(ev("STATE_DELTA", delta=[
        {"op": "replace", "path": "/stage", "value": "done"},
    ]))
    yield sse(ev("RUN_FINISHED", threadId=thread_id, runId=run_id,
                 result={"matterId": matter_id, "stage": "done"}))


def _summary_chunks(matter: dict[str, Any]) -> list[str]:
    flags = "、".join(f"{f['code']} {f['label']}" for f in matter["riskFlags"])
    return [
        f"已定位 Matter {matter['matterId']}",
        f"（{matter['title']}）。",
        f"当前阶段 {matter['level']}，",
        f"文档 {matter['documents']} 份，",
        f"脱敏门禁状态 {matter['sanitization']}。",
        f"主要风险：{flags}。",
    ]


# --------------------------------------------------------------------------
# OpenUI Lang 渲染器：把 matter 数据编译成 DSL 文本
# --------------------------------------------------------------------------

def _q(s: str) -> str:
    """OpenUI 字符串字面量（单引号，内部单引号转义）。"""
    return "'" + str(s).replace("\\", "\\\\").replace("'", "\\'") + "'"


def render_openui_matter(m: dict[str, Any]) -> str:
    tone = {"sanitized": "success", "pending": "warning", "never": "danger"}.get(
        m["sanitization"], "neutral")
    lines: list[str] = []
    lines.append(f"root = Card({_q(m['title'])}, [")
    lines.append(f"  Header({_q(m['matterId'] + ' · ' + m['series'] + ' · ' + m['level'])}),")
    lines.append(f"  Badge({_q(m['sanitization'])}, tone={_q(tone)}),")
    lines.append("  KeyValue(rows=[")
    for k, v in [
        ("客户", m["client"]),
        ("相对方", m["counterparty"]),
        ("标的额", m["amount"]),
        ("管辖法院", m["court"]),
        ("立案日", m["filingDate"]),
        ("负责人", m["owner"]),
    ]:
        lines.append(f"    [{_q(k)}, {_q(v)}],")
    lines.append("  ]),")
    lines.append("  Section('风险', [")
    for f in m["riskFlags"]:
        lines.append(f"    Flag({_q(f['code'] + ' ' + f['label'])}, severity={_q(f['severity'])}),")
    lines.append("  ]),")
    lines.append("  Table(columns=['日期','事件'], rows=[")
    for t in m["timeline"]:
        lines.append(f"    [{_q(t['date'])}, {_q(t['event'])}],")
    lines.append("  ]),")
    lines.append("  Section('知识库命中', [")
    for h in m["kbHits"]:
        lines.append(f"    Hit({_q(h['doc'])}, score={h['score']}, note={_q(h['clause'])}),")
    lines.append("  ]),")
    lines.append("])")
    return "\n".join(lines)


# --------------------------------------------------------------------------
# FastAPI 应用
# --------------------------------------------------------------------------

app = FastAPI(title="pacgate AG-UI demo", version=APP_VERSION)
app.add_middleware(
    CORSMiddleware,
    allow_origins=["*"], allow_methods=["*"], allow_headers=["*"],
)

WEB_DIR = Path(__file__).resolve().parent.parent / "web"


@app.get("/health")
async def health() -> JSONResponse:
    return JSONResponse({
        "ok": True,
        "version": APP_VERSION,
        "protocol": AGUI_PROTOCOL,
        "matters": list(MATTERS),
    })


@app.get("/api/matters")
async def list_matters() -> JSONResponse:
    return JSONResponse({"items": list(MATTERS.values())})


@app.get("/api/matters/{matter_id}")
async def get_matter(matter_id: str) -> JSONResponse:
    m = MATTERS.get(matter_id)
    if not m:
        return JSONResponse({"error": "not found"}, status_code=404)
    return JSONResponse(m)


@app.get("/api/openui/{matter_id}")
async def get_openui(matter_id: str) -> JSONResponse:
    """只取 OpenUI 源文本，方便单独测试 parser。"""
    m = MATTERS.get(matter_id)
    if not m:
        return JSONResponse({"error": "not found"}, status_code=404)
    return JSONResponse({"matterId": matter_id, "source": render_openui_matter(m)})


@app.get("/agui/run")
async def agui_run_stream(matterId: str = DEFAULT_MATTER,
                          threadId: str | None = None) -> StreamingResponse:
    """GET 版本，给浏览器原生 EventSource 用（EventSource 不能 POST）。"""
    thread_id = threadId or f"thread-{uuid.uuid4().hex[:8]}"
    run_id = f"run-{uuid.uuid4().hex[:8]}"
    return StreamingResponse(
        matter_run_events(matterId, thread_id, run_id),
        media_type="text/event-stream",
        headers={"Cache-Control": "no-cache", "X-Accel-Buffering": "no"},
    )


@app.post("/agui/run")
async def agui_run_post(request: Request) -> StreamingResponse:
    """POST 版本，贴近 AG-UI 官方 transport（RunAgentInput -> SSE）。"""
    try:
        body = await request.json()
    except Exception:
        body = {}
    # 支持 {threadId, runId, messages:[...], state:{...}} 或简化的 {matterId}
    thread_id = body.get("threadId") or f"thread-{uuid.uuid4().hex[:8]}"
    run_id = body.get("runId") or f"run-{uuid.uuid4().hex[:8]}"
    matter_id = body.get("matterId") or DEFAULT_MATTER
    if not body.get("matterId") and body.get("messages"):
        text = " ".join(str(m.get("content", "")) for m in body["messages"])
        for mid in MATTERS:
            if mid in text:
                matter_id = mid
                break
    return StreamingResponse(
        matter_run_events(matter_id, thread_id, run_id),
        media_type="text/event-stream",
        headers={"Cache-Control": "no-cache", "X-Accel-Buffering": "no"},
    )


# 静态页面放最后，避免覆盖 /api
if WEB_DIR.exists():
    app.mount("/", StaticFiles(directory=str(WEB_DIR), html=True), name="web")
