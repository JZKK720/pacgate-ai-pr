# Pacgate-ai 安装与运维指南

> 供智方云工程师使用 - Pacgate-law 现场 3 天游走安装
> 版本 0.1.0 - Phase 1 试点

## 1. 概览

### 1.1 安装内容

- 两台 AIPC 机器，预装 Cubecloud Agent OS 表层
- Pacgate-ai 运行栈（pacgate-api + deer-flow + Postgres + nginx）
- qm 协作工作空间（通过 `qm up` 独立运行）
- Ollama 及预先拉取的法律模型
- 220 个法律工作流模板 + 30 个角色（预加载到 pacgate-api）

### 1.2 架构

```mermaid
graph TB
    subgraph "Client AIPC Machine"
        NGINX["nginx :8089<br/>入口"]
        API["pacgate-api :8080<br/>Rust 元数据 API"]
        DF["deer-flow :8001<br/>研究工作空间"]
        DB[("Postgres :5432<br/>元数据数据库")]
        QM["qm :8182<br/>协作工作空间"]
        OLLAMA["Ollama :11434<br/>本地运行，GPU/NPU"]
    end

    ATTORNEY["律师浏览器"] --> NGINX
    NGINX -->|"/"| API
    NGINX -->|"/api/"| API
    NGINX -->|"/research/"| DF
    ATTORNEY -->|"http://localhost:8182"| QM
    API --> DB
    DF --> API
    DF --> OLLAMA
    QM --> OLLAMA
    QM -->|"pacgate-qm CLI"| API
```

### 1.3 各组件放在哪里

| 组件 | 位置 | 所有者 |
|---|---|---|
| pacgate-api | Docker 容器（GHCR 镜像） | 智方云 |
| deer-flow | Docker 容器（GHCR 镜像） | 智方云 |
| qm | Docker 容器（通过 `qm up`） | 智方云 |
| Postgres | Docker 容器（命名卷） | 客户数据 |
| `./data/tenants/` | 主机文件系统（卷挂载） | 客户数据 |
| Ollama | Windows 本机运行（非 Docker） | 客户 |
| Agent OS 表层 | 本机运行（Hermes、Open WebUI 等） | 智方云 |
| `.env` | 主机文件系统（gitignored） | 客户密钥 |
| 工作流 YAML | 客户包 `workflows/`（参考） | 智方云 |

## 2. 安装前准备（第 1 天，进场前）

### 2.1 构建并验证 GHCR 镜像

```powershell
cd c:\Users\cubecloud-io\github-pr\pacgate-ai-pr

# 命名空间/版本于 2026-09-22 更正：发布位置为 ghcr.io/jzkk720，当前版本为 0.3.12。
# 旧写法使用 pacgate-ai 的 0.1.3，且前端推送的 0.1.0 标签从未创建，该推送只能失败。

# 构建 pacgate-api（Rust 1.94 多阶段）
docker build -t ghcr.io/jzkk720/pacgate-api:0.3.16 -f pacgate-ai/Dockerfile ./pacgate-ai

# 构建 pacgate-mcp 桥接镜像
docker build -t ghcr.io/jzkk720/pacgate-mcp:0.3.16 -f deploy/pacgate-mcp/Dockerfile ./deploy/pacgate-mcp

# 构建 deer-flow 包装镜像
docker build -t ghcr.io/jzkk720/deer-flow-pacgate:0.3.16 -f deploy/deer-flow-pacgate/Dockerfile .

# 构建 ocr-service（自 0.1.16 起为一等镜像）
docker build -t ghcr.io/jzkk720/ocr-service:0.3.16 -f deploy/ocr-service/Dockerfile ./deploy/ocr-service

# 构建 deer-flow 前端（构建时烘焙网关地址）
.\deploy\build-frontend.ps1 -Push

# 推送
docker push ghcr.io/jzkk720/pacgate-api:0.3.16
docker push ghcr.io/jzkk720/pacgate-mcp:0.3.16
docker push ghcr.io/jzkk720/deer-flow-pacgate:0.3.16
docker push ghcr.io/jzkk720/ocr-service:0.3.16
docker push ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.16

# 验证可拉取
docker pull ghcr.io/jzkk720/pacgate-api:0.3.16
docker pull ghcr.io/jzkk720/deer-flow-pacgate:0.3.16
```

注意：qm 没有 Docker 镜像，它通过 `deploy/qm-pacgate/` 目录里的 `qm up` 独立运行。

### 2.2 准备客户端安装包

客户端安装包位于 `deploy/client-bundle/`。请确认其中包含：

```
client-bundle/
├── compose.prod.yaml          ← pacgate-api + deer-flow + nginx + Postgres 的 Docker Compose
├── nginx/
│   └── default.conf           ← 运行时 nginx（路由 /api/ 和 /research/）
├── .env.example               ← 客户填写数据库密码 + JWT 密钥
├── install.ps1                ← 一键 Windows 安装脚本
├── ollama-models.txt          ← 需要预先拉取的模型
├── deer-flow-config.yaml      ← deer-flow 多模型配置（5 个模型，可切换）
├── setup-qm.ps1               ← qm 启动脚本（生成密钥、创建 .env）
├── README-client.md           ← 客户 IT 快速开始
├── workflows/                 ← 15 个 YAML 文件，220 个工作流模板（参考）
└── personas/
    └── README.md              ← 20 个执业领域 + 10 个 SOUL 角色参考
```

打包：`pwsh -File scripts/package-bundle.ps1`

**请勿使用 `Compress-Archive deploy/client-bundle/*`。** 实测 2026-10-29，该命令会把
活跃密钥与客户数据一并打进压缩包：`.env`、`.deer-flow-credentials`、
`qm-pacgate/.env`（约 15 个签名密钥）、`openviking/ov.conf`、
`openviking/workspace/`，以及 `data/`（2.39 GB 的运行数据库与案件文档）。Windows 上
以点开头的文件并不会被隐藏，因此 `*` 会全部匹配。该脚本改用白名单，逐一断言所列路径
存在，一旦禁止路径进入暂存目录就拒绝生成压缩包，并按 `setup-qm.ps1` 的做法从受版本控制
的源目录 `deploy/qm-pacgate` 取 qm 部署。产物为 84 个文件 / 1.47 MB，且只附带
`.env.example`。

### 2.3 准备 qm 部署

```powershell
cd deploy/qm-pacgate
npm ci            # 或 npm install
npm exec qm -- check       # 必须通过
npm exec qm -- sandbox build  # 必须成功构建
```

## 3. 安装第 1 天 - 硬件与基础软件

### 3.1 开箱并配置 AIPC 机器

- 连接 GPU 扩展坞
- 在 BIOS 中启用虚拟化
- 安装 Windows 11 更新
- 安装 AMD Adrenalin 驱动（GPU）
- 安装 Docker Desktop（WSL2 后端）
- 安装 Ollama（来自 ollama.com 的 Windows 原生版本）
- 安装 Node.js 24+（供 qm 使用）

### 3.2 拉取 Ollama 模型

```powershell
ollama pull deepseek-v4-flash:0731-cloud
ollama pull deepseek-v4-pro:0813-cloud
ollama pull nomic-embed-text:latest
ollama list   # 验证
```

### 3.3 部署主栈

**AIPC 1 与 AIPC 2 是 git 克隆，不是 zip 解压。** 依据有三处：
`AIPC-DEPLOYMENT-HANDBOOK.md` 的 Stage 1、`plans/027-hx370-64gb-install-verify.md`
第 1 条说明（"就地安装…同一 commit、同一 pin"），以及 `README-client.md` 第 3 步。
本节此前写作 `Expand-Archive ... -DestinationPath C:\pacgate` 与 `cd C:\pacgate`，
与上述三处均矛盾，会把现场工程师带到一个并不存在的路径。

```powershell
cd C:\
git clone https://github.com/JZKK720/pacgate-ai-pr.git
cd pacgate-ai-pr\deploy\client-bundle

# 配置
copy .env.example .env
notepad .env    # 填写 PACGATE_DB_PASSWORD、PACGATE_JWT_SECRET、PACGATE_TENANT_ID

# 运行安装脚本
.\install.ps1
```

验证：
```powershell
docker compose -f compose.prod.yaml ps    # 所有服务都应运行
curl http://localhost:8089/health    # 返回 ok
```

#### 更新已有安装

```powershell
cd C:\pacgate-ai-pr\deploy\client-bundle
.\install.ps1 -Update
```

`-Update` 会：fast-forward 仓库、重新渲染 MCP 配置、拉取新的 GHCR 镜像、启动主栈、
重载 nginx，并**重启** deer-flow 与前端，使绑定挂载的 `patches/*.py` 与
`next.config.js` 生效。若机器上存在本地改动，它会拒绝而非猜测：已跟踪文件的未提交修改
会保持原样并列出清单。

请勿单独执行 `git pull`，也请勿手工修改镜像 pin。

#### zip 路径（仅用于无法 git 的机器）

`pwsh -File scripts/package-bundle.ps1` 为无法克隆的机器生成安装包。**它不是
AIPC 1 / AIPC 2 的路径。**

```powershell
Expand-Archive pacgate-client-bundle-v<version>.zip -DestinationPath C:\pacgate
cd C:\pacgate-ai-pr\deploy\client-bundle
copy .env.example .env ; notepad .env
.\install.ps1
```

切勿使用 `Compress-Archive deploy/client-bundle/*`：Windows 上以点开头的文件并不会被
隐藏，该通配符会把 `.env`、`.deer-flow-credentials`、`qm-pacgate/.env`（约 15 个签名
密钥）、`openviking/ov.conf`、`openviking/workspace/` 以及 `data/`（2.39 GB 的运行
数据库与案件文档）一并打包。该脚本使用白名单，一旦禁止路径进入暂存目录就拒绝生成，
产物为 84 个文件 / 1.47 MB。

### 3.4 初始化默认租户

pacgate-api 要求先有租户，用户注册才会生效。

```powershell
# 在 Postgres 中创建租户
docker exec pacgate-db psql -U pacgate -c "INSERT INTO tenants (name, slug) VALUES ('Pacgate Law', 'pacgate-law');"

# 注册管理员用户
$body = @{email="admin@pacgate-law.com"; password="<strong-password>"} | ConvertTo-Json
Invoke-RestMethod -Uri "http://localhost:8089/api/auth/register" -Method POST -Body $body -ContentType "application/json"
```

## 4. 安装第 2 天 - qm + Agent OS 表层

### 4.1 设置 qm 协作工作空间

```powershell
# 1. 在 pacgate-api 中注册 bridge 服务账号
$body = @{email="qm-bridge@pacgate.local"; password="<generate-strong-password>"} | ConvertTo-Json
Invoke-RestMethod -Uri "http://localhost:8089/api/auth/register" -Method POST -Body $body -ContentType "application/json"

# 2. 暂存 qm-pacgate（从 deploy/qm-pacgate 复制，跳过 .env 与 node_modules）
cd C:\pacgate-ai-pr\deploy\client-bundle
.\setup-qm.ps1
# setup-qm.ps1 会生成签名密钥、创建 qm-pacgate\.env、提示输入管理员邮箱
# 与 bridge 凭据，并运行 qm check + sandbox build。
# 不需要手工复制目录——脚本自己完成暂存。

# 3. 启动 qm
cd C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate
npm exec qm -- up

# 5. 验证
# 打开 http://localhost:8182 → qm Web UI 正常加载
# 使用管理员邮箱登录
```

### 4.2 配置 Cubecloud Agent OS 表层

以下是安装在 AIPC 本机上的 Cubecloud 内部工具：

- **Hermes**：配置记忆 + 任务追踪，指向 pacgate-api
- **Open WebUI**：连接 Ollama，配置法律系统提示词
- **OpenSpace**：设置团队工作空间和事项可见性
- **IronClaw**：配置安全边界 + 审批路径

### 4.3 验证 deer-flow 研究工作空间

```powershell
# 打开 http://localhost:8089/research/
# 先选择一个事项（如果还没有就先创建）
# 询问：“总结中国近期 force majeure（不可抗力）相关案例法”
# 验证：返回结果包含引用
# 验证：结果已保存到事项记忆中
```

### 4.4 验证 qm 协作工作空间

```powershell
# 在 qm 聊天里（http://localhost:8182）输入：
# “列出可用的 Pacgate 工作流”
# agent 应调用 pacgate-qm 并返回工作流分类

# 然后输入：
# “为 Channel Alpha 事项执行合同审查工作流”
# agent 应调用 pacgate-qm execute-workflow
```

## 5. 安装第 3 天 - 培训 + 交接

### 5.1 管理员培训

向客户 IT 管理员演示以下内容：

| 任务 | 命令 |
|------|------|
| 启动/停止栈 | `docker compose -f compose.prod.yaml up -d` / `down` |
| 更新 | `.\install.ps1 -Update` |
| 查看日志 | `docker compose -f compose.prod.yaml logs -f` |
| 切换 deer-flow 模型 | 编辑 `deer-flow-config.yaml`，重启 deer-flow 容器 |
| 切换 qm 模型 | 编辑 `qm.config.jsonc` 中的 `MODEL_NAME`，然后 `qm down` + `qm up` |
| 注册新用户 | `POST /api/auth/register` |
| 备份数据库 | `docker exec pacgate-db pg_dump -U pacgate pacgate > backup.sql` |
| 检查服务健康 | `curl http://localhost:8089/health` |

### 5.2 律师培训

按 `deploy/USER-MANUAL.md` 演示：
- 研究模式（deer-flow，`http://localhost:8089/research/`）
- 协作模式（qm，`http://localhost:8182`）
- 文档上传 + 工作流执行

### 5.3 交接清单

- [ ] 两台 AIPC 机器都已运行
- [ ] Docker 栈健康（`docker compose ps`）
- [ ] qm 已运行（`npm exec qm -- status`）
- [ ] Ollama 模型已拉取（`ollama list`）
- [ ] 默认租户已在 pacgate-api 中初始化
- [ ] 管理员用户已注册
- [ ] Bridge 服务账号已注册
- [ ] 如需局域网访问，端口 8089 的防火墙规则已放行
- [ ] Agent OS 表层已配置完成
- [ ] 律师已完成培训
- [ ] `.env` 已安全备份（不要放进 git）
- [ ] qm `.env` 已安全备份（包含签名密钥）

## 6. 运维

### 6.1 切换模型（deer-flow）

1. 编辑 `C:\pacgate-ai-pr\deploy\client-bundle\deer-flow-config.yaml`
2. 调整 `models` 列表顺序（第一项即默认模型）
3. 重启：`docker compose -f compose.prod.yaml restart deer-flow`
4. 验证：打开 `http://localhost:8089/research/` 并发送测试消息

### 6.2 切换模型（qm）

1. 编辑 `C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate\qm.config.jsonc`
2. 修改 `MODEL_NAME` 为所需的 Ollama 模型
3. 重启：`cd C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate && npm exec qm -- down && npm exec qm -- up`
4. 验证：打开 `http://localhost:8182` 并发送测试消息

### 6.3 新增律师用户

```powershell
$body = @{email="new.attorney@pacgate-law.com"; password="<temp-password>"} | ConvertTo-Json
Invoke-RestMethod -Uri "http://localhost:8089/api/auth/register" -Method POST -Body $body -ContentType "application/json"
```

该用户现在可以同时登录研究（deer-flow）和协作（qm）两个入口。
如有需要，可通过 pacgate-api 管理端接口给该用户分配 SOUL 角色。

### 6.4 更新栈

1. 智方云发布新的客户端安装包版本
2. 客户 AIPC 上执行：`.install.ps1 -Update`
3. 这会拉取新的 GHCR 镜像并重启容器
4. `./data/tenants/` 会保留（卷挂载）
5. Postgres 数据会保留（命名卷）

### 6.5 备份

| 内容 | 方法 | 频率 |
|------|------|------|
| 事项数据 | 复制 `C:\pacgate-ai-pr\deploy\client-bundle\data\tenants\` | 每周 |
| 数据库 | `docker exec pacgate-db pg_dump -U pacgate pacgate > backup.sql` | 每周 |
| qm 状态 | 备份 `C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate\.env`（包含签名密钥） | 安装时一次 |
| `.env` | 安全备份 `C:\pacgate-ai-pr\deploy\client-bundle\.env` | 安装时一次 |

### 6.6 控制 deer-flow 会话存储的增长

`client-bundle\data\deer-flow\` 是 deer-flow 的绑定挂载（`./data:/data`），
每次研究会话都会让它增长。该目录被 gitignore，仓库里没有任何检查在监控它，
磁盘写满时也不会有门禁报红。

有两类内容会增长，且**不能混为一谈**：

| 内容 | 增长方式 | 性质 |
|------|----------|------|
| `users/<user>/threads/<id>/` | 每个会话，1 MB 至 500 MB+ | 代理工作区：上传件、生成的文书、临时文件，以及代理自建的 `.venv` |
| `checkpoints.db-wal` | 每次运行，未做检查点前无上限 | 尚未合并回主库的 SQLite 页 |

2026-10-30 在本机实测：合计 2.4 GB，其中 2026-10-21 的一个会话里有一个
517 MB 的代理自建 `.venv`，WAL 为 470 MB。

```powershell
# 仅报告 —— 不删除任何内容
.\scripts\clean-thread-workspaces.ps1

# 预览某条规则会删除什么，但不实际删除
.\scripts\clean-thread-workspaces.ps1 -OlderThanDays 30 -WhatIf

# 删除最后活动时间超过 30 天的会话，保留最近 5 个
.\scripts\clean-thread-workspaces.ps1 -OlderThanDays 30 -Delete

# 仅回收 WAL，不删除任何会话（请在空闲时段执行）
.\scripts\clean-thread-workspaces.ps1 -CheckpointWal
```

**不要手工删除这些目录。** 一个会话由三处记录组成，必须保持一致：目录本身、
`checkpoints.db` 中的行，以及支撑 `/threads/search` 的 `store` 表中的条目。
只删目录会留下一个仍然出现在界面上、但下载任何文件都返回 404 的会话。脚本
通过 `DELETE /api/threads/{id}` 删除，三处一并清除。

**绝不要把 `checkpoints.db-wal` 当作普通文件删除。** 它包含尚未合并回主库的
已提交页。请使用 `-CheckpointWal`（`PRAGMA wal_checkpoint(TRUNCATE)`），实测
由 470 MB 降至 0 MB，`integrity_check = ok`，5,955 条检查点记录完整无损。

事项数据、文书和知识库都在 Postgres 中，本节不涉及它们，这里只处理运行历史。

## 7. 故障排查

### 容器起不来

```powershell
# 检查 .env 里是否是真实值（不是占位符）
Get-Content .env

# 检查 Docker Desktop 是否启动
docker info

# 检查 8089 端口是否被占用
netstat -an | findstr 8089

# 检查日志
docker compose -f compose.prod.yaml logs <service>
```

### 容器访问不到 Ollama

```powershell
ollama list    # 应该能看到模型
docker run --rm curlimages/curl http://host.docker.internal:11434/api/tags
# 如果失败：检查 Ollama 是否作为 Windows 服务运行
```

### GPU 没有被识别

```powershell
ollama ps    # 输出里应该能看到 GPU
# 如果没有 GPU：检查 AMD Adrenalin 驱动，检查 BIOS 是否启用虚拟化
```

### qm 启动失败

```powershell
cd C:\pacgate-ai-pr\deploy\client-bundle\qm-pacgate
npm exec qm -- check    # 校验配置
# 检查 .env 是否有所有必需密钥（不能留空）
# 检查签名密钥是否为 64 位十六进制字符串
# 检查 PACGATE_API_EMAIL / PASSWORD 是否正确
# 测试 bridge 登录：
#   $body = @{email="$env:PACGATE_API_EMAIL"; password="$env:PACGATE_API_PASSWORD"} | ConvertTo-Json
#   Invoke-RestMethod -Uri "http://localhost:8089/api/auth/login" -Method POST -Body $body -ContentType "application/json"
```

### deer-flow 报错

```powershell
curl http://localhost:8089/health    # 检查 API 是否健康
ollama show deepseek-v4-flash:0731-cloud  # 检查模型是否合法
docker compose -f compose.prod.yaml logs deer-flow  # 查看日志
```

## 8. 架构参考

### 8.1 GHCR 镜像

| 镜像 | 内容 | 基础镜像 |
|---|---|---|
| `ghcr.io/jzkk720/pacgate-api:0.3.16` | Rust 二进制（pacgate-server）+ SQL migrations | `rust:1.94-bookworm` → `debian:bookworm-slim` |
| `ghcr.io/jzkk720/deer-flow-pacgate:0.3.16` | deer-flow 后端 + Python 适配器（176 行） | `ghcr.io/bytedance/deer-flow-backend`（固定 SHA） |
| `ghcr.io/jzkk720/pacgate-mcp:0.3.16` | pacgate-api MCP 桥接（29 个工具，含 DOCX 红线） | `python:3.12-slim` |
| `ghcr.io/jzkk720/deer-flow-frontend-pacgate:0.3.16` | deer-flow Next.js 检索界面 | `node:22-alpine` |
| `ghcr.io/jzkk720/ocr-service:0.3.16` | PaddleOCR 抽取服务 | `python:3.12-slim` |

### 8.2 数据流

1. 律师打开 `http://localhost:8089` → nginx → pacgate-api（着陆页）
2. 律师进入 `/research/` → nginx → deer-flow（研究工作空间）
3. deer-flow 调用 pacgate-api 获取事项记忆 + 文档存储
4. deer-flow 调用 Ollama 进行模型推理
5. 律师打开 `http://localhost:8182` → qm（协作工作空间）
6. qm agent 调用 `pacgate-qm` CLI → pacgate-api（工作流执行）

### 8.3 不进入任何镜像的内容（客户数据）

- `./data/tenants/{tenant_id}/` - 事项、文档、记忆
- Postgres 数据卷 - 元数据库
- `.env` - 密钥
- qm `.env` - 签名密钥 + bridge 凭据

### 8.4 参考文档

| 文档 | 面向对象 | 位置 |
|---|---|---|
| 本指南 | 智方云工程师（现场安装） | `deploy/SETUP-AND-OPERATIONS-ZH.md` |
| Deployment Guide | 智方云工程师（构建参考） | `deploy/DEPLOYMENT-GUIDE.md` |
| User Manual | 律师（日常使用） | `deploy/USER-MANUAL.md` |
| Client README | 客户 IT（快速开始） | `deploy/client-bundle/README-client.md` |
| Architecture Diagrams | 技术参考 | `deploy/ARCHITECTURE-DIAGRAMS.md` |
| Architecture Plans | 架构备忘 | `deploy/PLANS.md` |