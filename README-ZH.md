# Pacgate AI - 第一阶段本地试点

面向多租户律师事务所的隐私优先法律 AI 平台。无头 Rust 元数据网关，搭配 deer-flow 检索运行时、qm 协作运行时与 OpenViking 长期记忆模块。

**English:** [README.md](README.md) | [Staff Handbook](docs/PACGATE-LAW-STAFF-HANDBOOK.md)

## 版本：v0.3.31（2026年12月30日）

- **持久化的 DeerFlow 运行平面，引擎产物现在能落库。** Pacgate 记录每一次引擎运行、事件与产物引用，而不再抓取 DeerFlow 输出。引擎发布的 `CUSTOM`/`artifact` 事件会与事件插入在同一事务中投影进 `agent_run_artifacts`，重复投递是幂等空操作，不会丢失也不会产生重复行。迁移 `014` 允许该表接受仅含 `sourceRefId` 的引用，即 DeerFlow worker 实际发出的形状。AG-UI 仍是后端传输契约（`PACGATE_AGUI_ENABLED` 保持 `0`），前端继续渲染围栏式 OpenUI 卡片。
- **崩溃安全的取消与重放。** 运行 worker 负责租约、心跳、取消与保留期清理；`engine_cancel_ack` 与 `source_mismatch` 作为可审计事件写入，而不是事后推断。SSE 重放遵循 `Last-Event-ID`。
- **既有部署的迁移说明。** `011`-`014` 在 `pacgate-api` 启动时自动应用。`014` 仅在 `agent_run_artifacts` 的引用约束仍要求 `document_id` 或 `artifact_uri` 时改写该约束，之后即为空操作。
- **带作用域的服务令牌现在只列出其作用域内的事项。** `GET /api/matters` 曾把租户的全部事项列表返回给带作用域的服务令牌，而所有按 id 访问的路由都执行允许清单；deer-flow 代理把该列表当作“可用”，选中了作用域之外的事项，得到无法解释的 403。`list_matters` 现通过与 `ensure_matter` 相同的判定过滤；人工账号仍可见租户内全部事项。
- **事项记忆不再在 64 KiB 作用域上限处冻结。** 实测记忆文档在 deermem 默认 100 条事实外加摘要时已达 64.6 KB（紧凑 JSON）；新增一条事实就把 POST 推过 `MEMORY_MAX_BYTES`，每次抽取都返回 422，代理记忆停止更新而整套服务看起来仍然健康。上限保持不变，改由 deer-flow 配置约束工作包络（`max_facts: 60`、`hybrid-v1` 淘汰策略以保留最新事实、近重复合并、以及 `prompt_append` 摘要长度覆盖）。
- **`pacgate_sanitize_text` 不再指向作用域之外的事项。** 它曾把临时脱敏文档上传到 `matters[0]`，该事项可能不在服务令牌的允许清单内。现在优先使用 `PACGATE_MATTER_ID`（若在列表中），并在作用域拒绝时依次尝试列表中的下一个事项。
- **v0.3.27 是镜像集合一致的完整发布；v0.3.26 不是。** v0.3.26 构建未通过必需的 `laya-serve` manifest 校验：ModelScope 返回了“长度完整但内容错误”的 `model.safetensors`；旧预载脚本只核对大小，Dockerfile 才在 SHA-256 校验处发现错误，45 分钟超时又截断了重试。新预载脚本会对缓存与新下载的两个 checkpoint 逐一核验固定 SHA-256，工作流将传输上限提高到 120 分钟，并在第二次尝试保留已通过哈希的部分下载。v0.3.26 标签保持不变，且不得作为完整发布部署。
- **内置默认法律技能与 IMA（自 v0.3.28 起）。** 每个部署都随附百宸 v1.1.0 法律技能（`baichen-legal-docx`、`pacgate-legal-quotation`）与 `ima-skill`，作为只读默认技能种子位于 `deploy/client-bundle/deer-flow-skills/`。执行 `.\install.ps1 -Update` 时，旧的同名自定义副本会被移入（而不是删除）`data/deer-flow/_quarantine_skills_<stamp>/`，不完整的手工安装不再遮蔽完整的种子。百宸两个压缩包与已审核发行版逐字节一致；`ima-skill` 由上游 1.1.10 重新打包。IMA 凭证通过 `scripts/set-ima-credentials.ps1` 写入 `data/ima/client_id` 与 `data/ima/api_key`（不写入 `.env`）。**Rust 智能体通道（自 0.3.30 起）：** `pacgate-api` 在同一路径挂载 `/app/skills`，并把 `/data/ima` 挂载为 `/data/ima`；其进程内智能体循环（`POST /api/chat`、`/api/chat/stream`、`/api/workflows/:id/execute`）现已提供 `list_skills`、`read_skill`、`read_skill_file`、原生 `ima_api` 工具与 `ima_upload_to_kb`（同一组 `ima.qq.com` 接口，白名单限制，读取同一凭证文件；`ima_upload_to_kb` 为随包技能资产（如图片）执行完整上传门：预检、重名检查、签名 COS 上传、`add_knowledge`）。该通道的 Word 输出仍走 `generate_docx`（结构化 JSON）；带品牌的百宸脚本仍只在 deer-flow 通道运行。
- **客户端需要做什么。** 拉取全部 0.3.30 镜像，并重建包含 `laya` profile 的整套 bundle：`docker compose --profile laya pull && docker compose --profile laya up -d`。只重建 `pacgate-api`/`pacgate-mcp` 不完整：deer-flow 会在启动时读取新的记忆预算，必需的 laya 镜像也必须存在。请在没有任何已修改受跟踪文件的检出目录中运行 `.\install.ps1 -Update`，以便同时刷新挂载的补丁、配置与内置技能；仓库刷新被跳过时只会更新镜像，旧版挂载代码仍然生效。已有超出工作包络的 deer-flow 记忆会在下一次抽取时裁剪；如需立即裁剪，先保留最新 60 条事实。

- **既有 QM 原位升级现会同步实时模型注册状态。** `install.ps1 -Update` 不再假定复制配置
  就能改变模型选择器。它会重新向 QM 注册 Ollama provider，把 Inkling Small 恢复为组织
  基础模型，并保留 Inkling、MiniMax 与 DeepSeek 三项可选，兼容旧 AIPC 曾把 MiniMax
  默认值持久化进 Postgres 的状态。
- **强制全链路法律旅程现已真正验证语义召回。** OpenViking 闸门会写入唯一命名的 matter，
  并断言保留下来的法律条件，不再依赖摘要器可以合理删掉的通用 "acceptance probe" 标签。
  `-RequireAllLanes` 现已通过全部 20 项断言，包括 `remember -> 建索引 -> find`。
- **OpenViking 现已在 Ollama 上正确使用原始 JSON 模式做记忆抽取。** 模型配置同时设置
  `reasoning_effort: "none"` 与 Ollama 原生的 `format: "json"` 请求字段。Qwen4 现可返回
  可解析的抽取结果，实际 `remember -> 建索引 -> 语义 find` 链路能够召回已提交的记忆，而不再出现
  写入已接受但召回为空的假成功。
- **外部法律检索不再等待卡住的连接器。** 路由层为每个数据源统一设置 25 秒上限，
  覆盖没有内部 HTTP 超时的连接器。快速数据源仍可返回部分结果，慢数据源会被记录并跳过，
  不再耗尽调用方的请求期限。
- **AIPC 2026-12 模型配置，支持原位升级。** 已部署、具备 32 GB 内存与
  16 GB 独显的客户端只需执行一次
  `.\install.ps1 -Update -ModelProfile Aipc32`；后续升级会保留所选配置。Aipc32 使用
  Inkling Small 作为云端主模型、MiniMax 作为云端辅助、DeepSeek 1214 与 GLM 5.4 作为云端专家模型、
  Qwen4 作为本地主模型、Inkling Mini 作为本地副模型、Nemotron E4B 作为紧凑回退。
  OpenViking 的记忆抽取 VLM 在所有配置下统一使用 Nemotron E4B
  （`nemotron-3.5-bolt:e4b-q8_0`，9.8 GB，适配 16 GB 显卡），嵌入继续使用 Nomic 768 维；
  分块仍是算法处理，不需要再增加生成模型。两台客户机（AIPC1 与 AIPC2）的 OpenViking
  配置与 Aipc32 DeerFlow YAML 完全一致。
- **交互卡片直接出现在对话流中，不再有单独的控制台页面。** deer-flow 聊天界面把模型回复中的 ```openui 围栏渲染为实时的 `@openuidev/react-ui` 卡片。内置的 `openui-cards` 技能教会模型何时输出。围栏由 streamdown 管线拆分并在原位渲染，matter 摘要、文档清单或对比表因此保持其结构化布局，而不是退化为一段密集文字。
  - **卡片按钮与所在会话绑定。** 带 `@ToAssistant` 的 `Button` 被点击后，会作为该会话中的一条真实用户消息发出，携带被点按钮的标签以及 `additional_kwargs.openui_action` 记录（`{ type, params?, form_name?, form_state? }`），模型无需律师重新输入即可据此继续。侧边栏（sidecar）聊天定位到侧边栏的线程；在尚未生成 thread id 之前点击，也会被路由到即将创建的线程，而不是被丢弃。
  - **`@OpenUrl` 只导航，不进入模型。** 仅允许 `http:`、`https:` 与站点根相对路径；`javascript:`、`data:`、`vbscript:` 及协议相对 URL 一律拒绝。
  - **AG-UI 控制台已移除。** `/workspace/agui` 及前端的 `/api/agui/run` 代理均已删除；`pacgate-api` 侧的 `/api/agui/run` 路由保留给讲 AG-UI 协议的接入方，且默认关闭（`PACGATE_AGUI_ENABLED=0`）。此前若前端配置不当，这条代理路径可以在浏览器未验证会话的情况下消耗部署的 service token —— 该路径现已不存在。
- **`v0.3.20` 交付的是 `0.3.19` 之后落地的交付链路修复。** `v0.3.19` 打出时，两项修复尚未进入 `main`，仅凭版本号递增并没有带上它们：一是 `deliverable-docx` skill 及其提示词指针（让 agent 真正按 `officecli` 配方产出文档），二是修复 DeerFlow 运行平面对 `/engine-events` 返回的 JSON 数组按对象解析而报错的问题——这正是 pacgate `agent_runs` 行长期停留在 `running` 的原因。两者均已包含在 `v0.3.20` 中。
- **第一方镜像均为 0.3.20**，可匿名拉取。`v0.3.12` 标签保持不可变，但因发布评审发现部署缺陷，其全栈发布已主动停止；`v0.3.19` 现已被 `v0.3.20` 取代。
- **本版同时交付渲染与动作链路。** `v0.3.10` 只交付围栏渲染器，按钮能画出来但点击无效；本版本使卡片真正可交互。


- **DOCX 红线修订，带 Word 原生修订标记。** 新增三个 MCP 工具——`pacgate_redline_compare`、`pacgate_redline_accept`、`pacgate_redline_reject`——把两份已存文档合成为带真实 `<w:ins>`/`<w:del>` 标记的 `.docx`，审核律师可在 Word 中逐条接受或拒绝修订，而无需阅读叙述式 diff。pacgate-mcp 桥接镜像的对外工具数由 **26 增至 29**。
  - **产物在返回前已通过校验。** `compare()` 会断言：接受全部修订后**精确**还原新文档，拒绝全部修订后**精确**还原原文档。任一不成立即**拒绝返回**，因为这种失败对审核者不可见——他们看到的是看似合理的差异，进而批准了两份文档都不存在的文本。
  - **中文支持，粒度到词。** 在中文合同条款上实测，修订落在变更处而非整句：`12`→`11`、`31`→`30`、`壹`→`贰`、插入 `五`、`专用`→`普通`。评估过的替代库（`redlines`）在中文输入下替换**整句**，因为中文没有可用于分词的空格。
  - **引擎与许可。** `docx-scalpel` 0.13.0（MIT），Docxodus 的 Python 客户端。版本精确锁定；自带自包含的 manylinux wheel。
- **失败结果现在给出下一步动作。** pacgate-mcp 的每一种错误形态都带 `repair_hint`：未配置服务的结果会点名环境变量并明确"重试无意义"；条款被截断时给出**计算所得**的切分尺寸（`suggested_max_chars`、`fraction_read`、`suggested_parts`），数据取自 laya 自身的 token 计数；语言不适用而扣留结论时，会点名替代工具**及其参数**。只描述故障而不给出可改动之处，agent 就只会重复发起同一调用。
- **新增两道闸门。** `test-docx-redline.ps1`（8 项断言：镜像内引擎存在、真实 `w:ins`/`w:del`、双向还原、作者不是引擎默认值、中文粒度按跨度衡量）与 `test-mcp-repair-hints.ps1`（26 项断言，已做变异测试）。二者均纳入 `run-all-checks.ps1`。
- **运维注意（镜像层面）。** `pacgate-mcp` 现依赖 `libicu`。其内置 .NET 宿主在裸 `python:3.12-slim` 上会以*"Couldn't find a valid ICU package installed on the system"* 中止，因此 Dockerfile 安装了 `libicu-dev libssl3 libstdc++6 ca-certificates`。请勿移除该层，也不要将本镜像切换到 Alpine——该 wheel 为 `manylinux_2_28_x86_64`。
- **客户需要做什么。** 拉取下表新标签并重建 `pacgate-mcp`。无 API 变更、无 schema 变更、无配置变更。既有的非红线文档流程不受影响。
- **校验器不再把模型猜测当作残留证据。** `verdict()` 对**任何**存活片段都返回 `Block`，因此一个 `MatchSource::Model` 片段本身即可定案。循环性在于：`verify()` 会针对**已脱敏**文本重新运行检测器，模型检测器可能对脱敏器早已替换掉的文本、或其相邻碎片重新命中，而 `VerifyScope::inside_placeholder` 只排除完全落在占位符内部的片段。于是一个针对"已不存在的文本"的猜测，成了拒绝整份文档的理由。现按**证据类型**区分：规则命中（校验和、模式、上下文）属结构性证据，无条件阻断；模型命中属猜测，不再单独阻断。模型片段仍保留在 `residue` 与 `notes` 中，审核者依然可见。
- **解除了什么限制。** 此前因"仅有模型证据"而被 `blocked` 的文档，现在可以通过脱敏。修复前在本机实测：**868 个分块中有 397 个被阻断，涉及四份文档**，包括《合规律师实用Prompts指南》(144)、《基金律师实用Prompts指南》(108)、《presented-pacgate-ai-平台实战教程》(docx 73 + pdf 70)。台账记录的存活片段是教科书式的占位人名（张三）、已注册的连接器名称（yuandian）与公开机构（黄山市人民政府、保定市国资委、平潭综合实验区国有资产管理局），均非客户身份信息。
- **客户需要做什么。** 拉取 `ghcr.io/jzkk720/pacgate-api:0.3.31`，然后**重新脱敏**受影响的文档：`POST /api/documents/:id/sanitize`，请求体为 `{"data_level":"T3"}`。判定结果在脱敏时计算并存储，因此既有的 `blocked` 记录在重新脱敏前仍为阻断状态，仅拉取镜像不会解除。请使用 `/sanitize`，**不要**用 `/sanitize-rescan`：后者是只读检查，只报告 `chunks_offending`，不会提升任何分块。
- **未变更的部分。** 无 API 变更、无 schema 变更、无配置变更、无新增接口。本次为判定规则修复。其余镜像内容未变，仅因流水线没有按路径过滤而一并重建。

### 承接（未改动，仍有效）

以下内容已随 0.2.34 发布并继续有效，单列于此，不再作为后续版本的变更重复陈述。

- **文档正文读取统一为一个准入判断。** `/api/documents/:id/download` 会拒绝 `pending` 文档，而 `/api/documents/:id/extract` 却返回其正文——租户校验是它唯一的校验。二者现均调用 `pacgate_api::egress::assert_readable`，且**每次读取与每次拒绝都写入审计行**（`document.read`，含 `purpose`、`document_state`、`data_level` 与 `outcome`）。根因是结构性的而非笔误：每个 handler 各自维护一条规则，因此后来新增的第三个 handler 无规则可继承。`documents.rs` 现已锁定返回正文的 handler 清单，新增而未接入该统一入口者会导致测试失败。
- **`/extract` 不再返回脱敏前的 spans。** `document_spans.text` 保存的是抽取器当时读到的文本，而去标识任务从不重写该表——脱敏产物写入 `kb_chunks`。因此 `sanitized` 文档的缓存抽取会在 `spans[].text` 中返回**原始正文**，而顶层 `text` 字段看起来却是干净的；仅对 `text` 加闸会得到一个"读起来像已修完"的半修结果。现在已脱敏文档的抽取只从 `kb_chunks` 返回脱敏后的 `text`，且不返回 spans，因为脱敏文本没有可对应的页面坐标。这是真实的能力收缩，在此明示，而非留给使用者自行发现。
- **无法解析的 `max_data_level` 一律拒绝，不再悄然放宽。** `kb_search` 曾以 `.and_then(from_code).unwrap_or(T3)` 解析密级上限，于是请求 `T1` 但拼写有误的调用方会拿到 `T3` 内容——过滤恰在"披露更多"的方向上失效，且返回 200、毫无提示。未传该参数仍默认 `T3`；传了但无效现返回 400。这才使手册中"检索不会悄然放宽范围"成为对代码的描述，而非意图。
- **外部连接器检索移除 `data_level`。** 该参数曾被校验、以"tagged for audit"记入日志，随后被丢弃——`SearchQuery` 并无密级字段，因为连接器返回的是无百宸密级的第三方结果，且当时没有任何代码写入审计行。接受该参数构成虚假的合规信号，故现返回 400，MCP 工具也不再提供该参数。真正执行过滤的是 `/api/kb/search`。
- **边界规则现已有真实执行，并如实报告无法执行的部分。** `EnforcementPoint` 声明了三个变体、每个都带注释说明红线在何处执行，随后在 SOUL 人格定义中被写入 35 次，**却从未被读取**——全仓检索该字段只返回其自身声明。于是所有标记为 `WorkflowGate` 或 `ApiMiddleware` 的规则，实际行为与 `AgentPrompt` 完全相同，但在人格源码中读起来却像一个平台级控制，包括 `"No legal conclusion without Sylvie's review"` 与 `"Block any output with unverified citations"`。两项改动关闭此缺口：
  - **提示词不再宣称不存在的控制。** `pacgate_core::enforcement::render_rules_for_prompt` 将规则拆分为 `enforced outside the model` 与 `self-check` 两节。此前 35 条规则全部以同一格式置于单一 `BOUNDARY RULES (red lines)` 标题下，等于告诉模型存在 16 个外部闸门。
  - **现有一道闸门已真正建成：引证与原文核验。** `enforcement::evaluate_turn` 将 `CitationRef.verbatim` 与被引文档的**脱敏**正文比对（沿用智能体工具所用同一 fail-closed 的 `sanitised_text` 契约——核验器也是一个读取方）。引文未找到、或来源无法读取，均判定为不支持。全角/半角标点与抽取产生的空白已归一化，PDF 换行不会造成误判；但数字被篡改仍会判定为不符。
  - **其余所有对外宣称的闸门均报告为 `not_implemented`，而非通过。** `ChatResponse.enforcement` 与新增的 `SsePayload::Enforcement` 帧携带逐条规则结论，并写入 `audit_log`（`chat.boundary_gate.evaluated` / `.violated`）。流式路径同样执行闸门：只在缓冲端点上生效的闸门，等于有两套代码路径的建议。
  - 2026-11-09 实测：16 条声明外部执行的规则中，**1 条已建成、15 条未建成**。`pacgate-persona` 锁定这两个数字，使规则无法被悄悄重新贴标——已通过把一条 `AgentPrompt` 规则改标为 `WorkflowGate` 做反向验证，测试套件随即失败。
- **本地服务代理修复。** 未设置 `*_PROXY` 时，`reqwest` 0.12 会采用操作系统代理，而该配置不带本机回环豁免。由此产生两个后果，现均由 `pacgate_core::http::local_service_client` 关闭（清除平台代理，同时保留运维显式配置的 `HTTP(S)_PROXY` 用于远程供应商）：
  - **在 Windows 上，回环调用直接失效。** 平台设置不会绕过 `127.0.0.0/8`，因此发往 `http://127.0.0.1:<port>` 的调用被送到代理并返回 `502 Bad Gateway`。2026-11-04 实测：`pacgate-agent` 12 个测试中 6 个因此失败，设置 `NO_PROXY` 后 12 个全部通过。现豁免 `localhost`、`127.0.0.0/8`、`::1`、`*.local` 与 `host.docker.internal`。
  - **已部署容器不会继承代理**（实测：运行中的 `pacgate-api` 无任何 `*_PROXY` 变量），因此客户端访问 Ollama、OCR 与向量嵌入的调用并未受影响。为避免某台机器或某个镜像设置了代理后把内部流量静默转走，这些客户端同样改用新的构造函数。
- Rust 元数据核心：12 个 crate + 4 个 WASM crate，冒烟/智能体/工作流/集成测试全部通过
- 15 个文件共 220 个 YAML 工作流模板
- 30 个法律角色人格（20 个业务领域 + 10 个 SOUL）
- Rust `default_router()` 中有 10 个数据源连接器（元典、北大法宝、企查查、法源开、CourtListener、SEC EDGAR、GLEIF、Vaquill、EUR-Lex、OpenCorporates）——deer-flow MCP 面暴露 17 个已启用服务器
- RAG 检索（pgvector + tsvector + Ollama 嵌入，T1-T4 数据分级过滤）— 完全本地运行
- OpenViking 记忆模块：经 qm 桥接的 ov-remember / ov-search / ov-read，deer-flow 内 MCP 召回
- 认证体系（JWT + argon2 + SOUL 解析中间件）
- pacgate-api 镜像：`ghcr.io/jzkk720/pacgate-api:0.3.31`（公开；LLM 路由遵循 `OLLAMA_BASE_URL`，支持按租户模型覆盖）
- deer-flow 封装镜像：`ghcr.io/jzkk720/deer-flow-pacgate:0.3.31`（公开）
- pacgate-mcp 桥接镜像：`ghcr.io/jzkk720/pacgate-mcp:0.3.31`（公开；暴露 **29** 个 MCP 工具，含文档/工作流与 DOCX 红线）
- deer-flow 前端封装镜像：`ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.31`（公开；构建时烘焙网关地址）
- OCR 服务镜像：`ghcr.io/jzkk720/ocr-service:0.3.31`（公开；PaddleOCR 抽取，自 0.1.16 起为一等镜像）
- qm 协作桥接已验证（Python CLI，HARNESS=pi，真实 Ollama）
- 客户部署包已入库：`deploy/client-bundle/` — 全新克隆安装路径已验证
- 知识图谱：935 节点、2220 条边、49 个社区
- 面向员工的用户手册（中英双语）位于 `docs/PACGATE-LAW-STAFF-HANDBOOK*.md`，附 PDF 导出

### 模型策略（2027 年 1 月 1 日更新）

| 角色 | 模型 |
|---|---|
| 云端主模型 | `inkling-2-small:cloud` |
| 云端辅助模型 | `minimax-m3.1-flash:cloud` |
| 云端专家回退模型 | `deepseek-v4.1-flash:1214-cloud` |
| 云端专家模型（第二） | `glm-5.4:cloud` |
| 云端高速 Flash（模型选择器可选项，视觉 + 100 万上下文） | `kimi-k3.2-flash:cloud` |
| AIPC 本地主模型 | `qwen4:35b-a3b` |
| AIPC 本地副模型 | `inkling-2-mini:26b-a5b` |
| 小型/快速回退与 pacgate Mid/Low | `nemotron-3.5-bolt:e4b-q8_0` |
| RAG + OpenViking 嵌入 | `nomic-embed-text:latest` |

AIPC 的 32 GB 内存 + 16 GB RX 7600 XT 配置采用系统内存与独显混合驻留来
运行 Qwen4（36 GB）和 Inkling Mini（19 GB）；两者都不能被描述为完全驻留在
独显中。Nemotron 保留为紧凑、快速回退。Pacgate RAG 与 OpenViking 共用同一
Nomic 嵌入模型；OpenViking 分块是确定性算法，Nemotron E4B 的 VLM 仅承担语义抽取
或图像理解，因此暂时不需要第三个生成模型。`kimi-k3.2-flash:cloud` 仅作为
模型选择器中的显式可选项（选择 flash 模式时自动关闭隐藏思考通道，避免思考
耗尽输出预算），不会替代本地嵌入模型、PaddleOCR、脱敏 NER 或 Laya 本地判决
引擎。

事务所接受显式选择聊天与 QM 生成时将提示词发送到 ollama.com；DeerFlow 的
自动升级仍只走本地。文件存储、RAG 嵌入与 OpenViking 嵌入保持在 AIPC 本地。
云端标签模型仍需先执行 `ollama signin`。

## 快速部署

在每台 AIPC 上克隆仓库并按手册操作：

```powershell
git clone https://github.com/JZKK720/pacgate-ai-pr.git
cd pacgate-ai-pr
```

已部署旧版完整套件的机器不应重新克隆，而应原地升级：

```powershell
cd C:\pacgate-ai-pr\deploy\client-bundle
.\install.ps1 -Update -ModelProfile Aipc32
```

首次升级会把模型配置写入 `.env`；后续 `-Update` 可不重复传
`-ModelProfile`。安装器会仅快进更新仓库、拉取公开 GHCR 镜像、只补齐缺失的
Ollama 标签、刷新 QM，并更新运行中配置。

完整分步安装指南见 `deploy/AIPC-DEPLOYMENT-HANDBOOK.md`。GHCR 运行时镜像为公开包，无需 `docker login`。

## 系统架构

```
nginx :8081
├── /          -> pacgate-api :8080（Rust, Axum）
├── /api/      -> pacgate-api :8080
├── /research/ -> deer-flow :8001（Python, LangGraph）
└── qm :8182   ->（独立运行，经 qm up 启动）

Postgres :5432（元数据库）
OpenViking :1933（长期记忆模块，MCP）
Ollama :11434（原生安装，GPU/NPU）
```

两台 AIPC 完整运行同一套栈，各自独立可用。

## 主要目录

| 路径 | 用途 |
|------|------|
| `pacgate-ai/crates/` | Rust 工作区（12 个 crate） |
| `pacgate-ai/wasm-crates/` | WASM 沙箱 crate（文档校验、规则引擎、引用核对、条款解析） |
| `pacgate-adapters/python/` | deer-flow 适配器（176 行） |
| `pacgate-adapters/typescript/` | qm 合约库（8 项测试） |
| `deploy/client-bundle/` | 客户部署包（compose、install.ps1、nginx、qm 引导脚本） |
| `deploy/client-delivery/` | 客户交付包（文档 PDF + README 索引） |
| `deploy/handbooks/` | 集成手册（deer-flow/qm + OpenViking + pacgate 网关）+ 渲染脚本 |
| `deploy/qm-pacgate/` | qm 部署目录（配置、沙箱、桥接工具） |
| `deploy/AIPC-DEPLOYMENT-HANDBOOK.md` | 双 AIPC 分步安装指南 |
| `deploy/SETUP-AND-OPERATIONS-ZH.md` | 完整三天驻场安装指南（中文版） |
| `deploy/DEPLOYMENT-GUIDE.md` | 工程师级部署细节 |
| `docs/PACGATE-LAW-STAFF-HANDBOOK-ZH.md` | 员工使用手册（非技术向） |
| `docs/` | 方案页、建设计划、进度报告卡 |
| `docs/PACGATE-AI-BUILD-PLAN-PHASE1.md` | 第一阶段商务与技术计划 |

## GHCR 镜像

Pacgate 运行时镜像均为**公开**（已验证匿名拉取）。源码仓库保持私有。所有镜像由 `.github/workflows/build-ghcr.yml` 构建并推送到 GHCR，以确保两台 AIPC 保持同步。

**`ghcr.io/jzkk720/*` 是唯一的镜像命名空间，也是 `deploy/client-bundle/compose.prod.yaml` 唯一引用的命名空间。** 它同时是代码主仓库，发布全部五个镜像。`ghcr.io/pacgate-ai/*` 为遗留镜像：旧版本标签仍可拉取，但不再发布新版本，因此出现 `pacgate-ai` 引用即表示该文档已过时。若发现此类引用，请改用下表中的 `jzkk720` 标签。

> 2026-09-22 更正。本段此前表述相反（称 `pacgate-ai` 为唯一命名空间、`jzkk720` 不发布镜像且大多 404）。该说法在 plan 016 迁移命名空间之前成立，此后一直被反向描述。撰写时已验证：五个 `jzkk720/*:0.1.19` 镜像匿名拉取均返回 HTTP 200，`pacgate-ai/*:0.1.14` 仍可拉取但已被取代。

| 镜像 | 内容 | 基础镜像 |
|-------|----------|------|
| `ghcr.io/jzkk720/pacgate-api:0.3.31` | Rust 二进制 + SQL 迁移 | `rust:1.94-bookworm` -> `debian:bookworm-slim` |
| `ghcr.io/jzkk720/pacgate-mcp:0.3.31` | pacgate-api MCP 桥接（**29** 个工具，含文档/工作流/红线） | `python:3.12-slim` + `libicu` |
| `ghcr.io/jzkk720/deer-flow-pacgate:0.3.31` | deer-flow 后端 + Python 适配器 | `ghcr.io/bytedance/deer-flow-backend`（固定 SHA） |
| `ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.31` | deer-flow Next.js 检索界面（构建时烘焙网关地址） | `node:22-alpine` |
| `ghcr.io/jzkk720/ocr-service:0.3.31` | PaddleOCR 抽取服务（自 0.1.16 起为一等镜像） | `python:3.12-slim` |

每个镜像同时带有 `:latest` 标签，与版本标签保持同步。

qm 不使用 GHCR 镜像，通过入库的 `deploy/qm-pacgate/` 目录以 `qm up` 启动。

构建/推送流程与 owner 命名空间决策见 `deploy/README-BUILD.md`。

## 测试

```powershell
cd pacgate-ai
cargo check
cargo test -p pacgate-api --test smoke
cargo test -p pacgate-agent
cargo test -p pacgate-workflow --test yaml_loader
```

集成测试需要 `localhost:5433/pacgate_test` 上的 Postgres：

```powershell
$env:PACGATE_TEST_DATABASE_URL='postgres://hermes:changeme@localhost:5433/pacgate_test'
cargo test -p pacgate-api --test integration -- --ignored
```

TypeScript 适配器测试：

```powershell
cd pacgate-adapters/typescript
npm test
```

## 许可

私有仓库。第一阶段全部交付成果的版权归 Pacgate 所有。商务条款见 `docs/PACGATE-AI-BUILD-PLAN-PHASE1.md`。
