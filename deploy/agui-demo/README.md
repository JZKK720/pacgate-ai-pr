# pacgate · AG-UI × OpenUI — reference prototype (NOT SHIPPED)

Status: tracked reference, **not** wired into the shipped pacgate stack.
Promoted unchanged from a local working demo so it stops depending on one machine's
gitignored `client-bundle/data/` tree.

What this is:

- A standalone FastAPI + vanilla-JS demo of the AG-UI event protocol over SSE
  (`RUN_STARTED` → `STATE_SNAPSHOT` → `STATE_DELTA` → `STEP_*` → `TOOL_CALL_*` →
  `TEXT_MESSAGE_*` → `CUSTOM(openui)` → `RUN_FINISHED`).
- A hand-written OpenUI-style DSL parser (`web/openui.js`, 10 components, no eval,
  no network, no dependencies).

What this is **not**:

- Not the `pacgate-api` `/api/agui/run` implementation. The production route is
  `pacgate-ai/crates/pacgate-api/src/agui.rs`; it emits a simpler event set
  (`RUN_STARTED` / `TEXT_MESSAGE_START|CONTENT|END` / `RUN_FINISHED` / `RUN_ERROR`)
  with no `STATE_*` or `CUSTOM(openui)` events.
- Not wired into the shipped deer-flow frontend overlay. The shipped integration is different: the chat renders a fenced ```openui block emitted by the model, via `@openuidev/react-ui`; there is no AG-UI proxy in the frontend.

Superseded 2026-12-04. The product path is now: `openui-cards` skill -> model emits
a fenced ```` ```openui ```` block -> `splitOpenUiFences` -> `OpenUiView` (`@openuidev/react-ui`)
rendered inline by `MarkdownContent`. There is no `/workspace/agui` page and no
`/api/agui/run` proxy in the frontend. This directory is kept as a reference for the
AG-UI wire format only; do not build against it. To resurrect an AG-UI client,
use `pacgate-api`'s `/api/agui/run` (gate: `PACGATE_AGUI_ENABLED=1`) and add an
overlay route — do not extend this demo into production.

---

一个**零依赖、可离线跑通**的演示，用 pacgate 的 Matter 卡片场景，把两件事接在一起：

1. **AG-UI 事件协议**（`RUN_STARTED` → `STATE_SNAPSHOT` → `STATE_DELTA` → `STEP_*` → `TOOL_CALL_*` → `TEXT_MESSAGE_*` → `CUSTOM(openui)` → `RUN_FINISHED`），通过 FastAPI 的 SSE 端点按真实时序逐条下发。
2. **OpenUI Lang DSL**：服务端把卡片渲染成一段 DSL 文本，塞进 `CUSTOM(openui)` 事件；前端用一个自写的 parser 解析成组件树再渲染成 DOM。

关键在于两条链路**共用一个进程、一份源码**：SSE 是传输层，DSL 是表现层，中间没有构建工具、没有 npm install、没有 CDN。

---

## 一、跑起来

```bash
cd pacgate-agui-demo
python3 -m pip install -r requirements.txt      # 只有 fastapi + uvicorn
uvicorn server.app:app --host 127.0.0.1 --port 8010
```

浏览器打开 <http://127.0.0.1:8010/>，左上角下拉框切换 Matter，点「▶ 运行 run」。

页面三栏分别是：左边实时滚动的事件流、中间渲染出的卡片、右边客户端累积的 state JSON。中间栏还有「查看 DSL 源码」按钮，可以对照 DSL 文本和它渲染出的结果。

### 内置场景

| Matter | 业务线 | 看点 |
|---|---|---|
| `PAC-2026-0417` | Litigation · L5 | 竞业限制纠纷，2 条风险 Flag、3 条 KB 命中、完整时间线 |
| `PAC-2026-0512` | Compliance · L6 | GDPR/PIPL 双轨体检，跨境传输与 DPIA 缺口 |
| `PAC-2026-0633` | Fund · L5 | QFLP 基金二期，脱敏门禁 `pending`（徽章走 warning 色） |

---

## 二、HTTP 接口

| 方法 | 路径 | 用途 |
|---|---|---|
| GET | `/` | 演示页面 |
| GET | `/health` | 健康检查 |
| GET | `/api/matters` | 全部 Matter（`{"items":[...]}`） |
| GET | `/api/matters/{id}` | 单个 Matter 详情 |
| GET | `/api/openui/{id}` | 只取 DSL，返回 `{"matterId":..., "source":"..."}`（调试用） |
| GET | `/agui/run?matterId={id}` | **主链路**：AG-UI SSE 事件流，给浏览器 `EventSource` 用 |
| POST | `/agui/run` | 同上，body 走 AG-UI 官方 `RunAgentInput` 形态 |

GET 版本的查询参数名是 `matterId`（驼峰，跟 AG-UI 字段风格一致），默认 `PAC-2026-0417`。

POST 版本按优先级取 Matter：body 里显式 `matterId` → 否则从 `messages` 文本里找匹配的 Matter 号 → 都没有则用默认值。

**未知 id 不会静默回落**，而是先发 `RUN_ERROR`（`code: "MATTER_NOT_FOUND"`）再用 `RUN_FINISHED` 收尾——前端能明确区分「跑完了」和「跑失败了但流已正常结束」。这条路径在 `test/test_api.py` 里有断言。

命令行直接看事件流：

```bash
curl -N "http://127.0.0.1:8010/agui/run?matterId=PAC-2026-0417"
```

---

## 三、事件流长什么样

一次正常 run 共 27 条事件，顺序固定。下面是 0417 场景的实录（`STATE_DELTA` 内容截断）：

```
RUN_STARTED
STATE_SNAPSHOT          {"matter":null,"stage":"idle",
                         "sanitizationGate":"pending","toolLog":[]}
STEP_STARTED            resolve_matter
  TOOL_CALL_START       pacgate_read_memory (tc-1)
  TOOL_CALL_ARGS        {"matterId":"PAC-2026-0417"}
  TOOL_CALL_END
  TOOL_CALL_RESULT      {"ok":true,"matterId":"...","documents":47}
  STATE_DELTA           /matter, /stage→"resolved",
                        /sanitizationGate, /toolLog/-
STEP_FINISHED           resolve_matter
STEP_STARTED            kb_search
  TOOL_CALL_START       pacgate_kb_search (tc-2)
  TOOL_CALL_ARGS        {"query":"<matter 标题>","topK":3}
  TOOL_CALL_END
  TOOL_CALL_RESULT      {"hits":[...]}
  STATE_DELTA           /matter/kbHits
STEP_FINISHED           kb_search
TEXT_MESSAGE_START
  TEXT_MESSAGE_CONTENT × 6   逐句吐出摘要正文
TEXT_MESSAGE_END
CUSTOM                  name="openui", value={lang, source}
STATE_DELTA             /stage → "done"
RUN_FINISHED
```

两个 step、两个 tool call，工具名用的是真实名字 `pacgate_read_memory` 和 `pacgate_kb_search`——接真后端时事件形状不用改。

`STATE_DELTA` 是标准 JSON Patch（`op` / `path` / `value`），前端逐条 apply 而不是整包替换，所以右侧 state 面板能看到 `stage` 从 `idle` → `resolved` → `done` 推进，`toolLog` 一条条追加。

`CUSTOM` 事件：

```json
{ "type": "CUSTOM", "name": "openui",
  "value": { "lang": "openui", "source": "root = Card(...)" } }
```

---

## 四、DSL 长什么样

`/api/openui/PAC-2026-0417` 原样返回的 `source`：

```
root = Card('某某科技 诉 前员工 竞业限制纠纷', [
  Header('PAC-2026-0417 · Litigation · L5'),
  Badge('sanitized', tone='success'),
  KeyValue(rows=[
    ['客户', '某某科技有限公司'],
    ['相对方', '前员工 Z 某'],
    ['标的额', '¥ 12,400,000'],
    ['管辖法院', '上海市浦东新区人民法院'],
    ['立案日', '2026-09-18'],
    ['负责人', '诉讼组 · 陈律师'],
  ]),
  Section('风险', [
    Flag('R-07 管辖异议风险', severity='medium'),
    Flag('R-12 证据链缺环', severity='high'),
  ]),
  Table(columns=['日期','事件'], rows=[
    ['2026-09-18', '立案受理'],
    ['2026-10-11', '被告提出管辖异议'],
    ['2026-11-03', '管辖异议裁定驳回'],
  ]),
  Section('知识库命中', [
    Hit('竞业限制协议_2024.pdf', score=0.91, note='第 7 条 违约金'),
    Hit('员工手册_v3.docx', score=0.84, note='第 12 章 保密义务'),
    Hit('同类判决_(2025)沪0115民初8842号', score=0.79, note='裁判要旨'),
  ]),
])
```

结构很朴素：`root = <组件>(位置参数, 关键字参数)`，数组用 `[]`，字符串单双引号都行，支持数字、布尔、`null`。parser 不做表达式求值——没有变量、没有运算，除了函数调用和数组字面量之外没有别的语法，所以一百多行就写完，也不存在「DSL 里能跑任意代码」的风险面。

注册表共 10 个组件：`Card` / `Header` / `Badge` / `KeyValue` / `Section` / `Flag` / `Table` / `Hit` / `Text` / `Divider`。卡片场景实际用到 8 个（含 `Badge`），`Text` 和 `Divider` 留给正文段和分隔线。

`Table` 是直接挂在 `Card` 下的，没套 `Section`——服务端按「先事实、再风险、再时间线、再检索证据」的顺序铺，不为了结构对称硬加一层。

---

## 五、测试

三层，全绿才叫通：

```bash
node test/run-tests.mjs          # 28 项：parser / JSON Patch / 组件注册表
python3 test/test_api.py         # 31 项：HTTP 契约 + SSE 事件序列断言
node test/e2e-client.mjs         # 3 个场景：无头 DOM 渲染校验

# 可选：补前两层没管的传输层细节（需服务已起）
python3 test/smoke.py http://127.0.0.1:8010
```

`test_api.py` 自己会起一个临时 uvicorn，不用先手动跑服务；`smoke.py` 则打你给的那个地址，检查 SSE 响应头（`no-cache` / `X-Accel-Buffering: no`，缺了这两条过 Nginx 会被缓冲成一次性吐出）、POST 三种传参路径、静态资源 MIME、`index.html` 是否全部相对路径、并发 run 的 `threadId`/`runId` 是否互不重复。

第三层不依赖浏览器：它把 `openui.js` 和 `agui-client.js` 加载进一个极简的假 DOM，跑完整条 SSE → DSL → DOM 链路，然后用 parser 的 AST 数节点数，再比对渲染出的 DOM 类名与文本。三个 Matter 全部通过。

之所以用 AST 计数而不是字符串匹配：早期版本靠正则数 `Card(` 出现次数，DSL 里字符串内容一旦包含组件名就会误判。

---

## 六、目录

```
pacgate-agui-demo/
├── server/app.py            FastAPI + SSE，3 个 Matter 场景脚本
├── web/
│   ├── index.html           三栏布局，纯相对路径引用
│   ├── openui.js            DSL parser + 10 个组件的渲染器
│   ├── agui-client.js       SSE consumer + state reducer
│   └── style.css            OpenUI 组件样式
├── test/
│   ├── run-tests.mjs
│   ├── test_api.py
│   ├── e2e-client.mjs
│   └── smoke.py             打包前冒烟：响应头 / POST / MIME / 并发
├── requirements.txt
└── README.md
```

静态文件挂在根路径（`app.mount("/", StaticFiles(..., html=True))`），必须注册在所有 `/api`、`/agui` 路由之后，否则会把它们吞掉。

---

## 七、接到真 pacgate 要改什么

这个 demo 的边界很清楚：`server/app.py` 里的 `MATTERS` 是写死的字典，`matter_run_events()` 是照着真实工具调用形状手写的剧本。换成真后端时只需要动两处：

1. `matter_run_events()` 里两个 `TOOL_CALL_*` 块，换成真调 `pacgate_read_memory` / `pacgate_kb_search` 的 MCP 调用，把返回的 JSON 塞进 `TOOL_CALL_RESULT`。
2. 生成 DSL 的那一步，换成让模型按 schema 输出 OpenUI Lang（或服务端模板拼装），其余事件序列和前端一行不用改。

`STATE_SNAPSHOT` + `STATE_DELTA` 这一对是刻意保留的：真后端跑长任务时，前端靠它做断线重连后的状态恢复，而不是靠重放整个事件流。
