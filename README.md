# PenyCounts - 家庭记账系统

一个现代化的家庭记账应用，支持分类记账、多人分摊、人情往来、丰富的统计图表和 AI 聊天记账。

## 功能特性

- **用户系统**：邮箱注册（SMTP 验证）、JWT 认证、权限隔离
- **分类记账**：两级分类体系（预置 + 自定义），支持收入和支出
- **多人分摊**：一笔支出可关联多个家庭成员，费用自动平分
- **多币种**：支持 CNY、USD、EUR 等多种货币
- **人情往来**：记录红包礼金的送出与收到，按人汇总
- **统计图表**：月度趋势、分类占比、人员排名、人情汇总
- **AI 记账**：接入 LLM（LM Studio / OpenAI 兼容 API），通过聊天自然语言记账和查询
- **[MCP 接入](#mcp-接入)**：从 Cursor、Codex 或 Claude Code 查账、统计、记录收支和人情
- **Docker 部署**：一键 Docker Compose 部署

## 技术栈

| 层级 | 技术 |
|------|------|
| 前端 | React 19 + TypeScript + Vite + TailwindCSS v4 |
| UI 组件 | shadcn/ui 风格 (Radix UI + CVA) |
| 图表 | Recharts |
| 状态管理 | Zustand |
| 后端 | Rust + Axum |
| 数据库 | PostgreSQL 15 |
| 认证 | JWT + Argon2 密码哈希 |
| 邮件 | Lettre (SMTP) |
| 部署 | Docker + Docker Compose |

## 快速开始

### Docker 部署（推荐）

1. 克隆项目并配置环境变量：

```bash
git clone <repo-url>
cd PenyCounts
cp .env.example .env
```

2. 编辑 `.env` 文件，至少修改以下配置：

```bash
# 必须修改：JWT 密钥（随机字符串）
JWT_SECRET=your-random-secret-key-here

# 必须修改：SMTP 邮件配置
SMTP_HOST=smtp.qq.com        # QQ邮箱示例
SMTP_PORT=587
SMTP_USERNAME=your@qq.com
SMTP_PASSWORD=your-smtp-auth-code
SMTP_FROM=PenyCounts <your@qq.com>

# 按需修改：前端访问地址
FRONTEND_URL=http://localhost  # 或你的域名
```

3. 启动服务：

```bash
docker compose up -d --build
```

4. 访问 `http://localhost` 即可使用。

### 本地开发

**前置要求**：Rust, Node.js 20+, PostgreSQL

1. 启动 PostgreSQL 并创建数据库：

```bash
createdb penycounts
```

2. 配置环境变量：

```bash
cp .env.example .env
# 编辑 .env，设置 DATABASE_URL 和 SMTP 配置
# 开发模式 FRONTEND_URL 设为 http://localhost:3000
```

3. 启动后端：

```bash
cd backend
cargo run
```

4. 启动前端：

```bash
cd frontend
npm install
npm run dev
```

5. 前端访问 `http://localhost:3000`，API 自动代理到 `http://localhost:8080`。

## SMTP 配置示例

### QQ 邮箱

1. 开启 SMTP 服务：QQ邮箱 -> 设置 -> 账户 -> 开启 SMTP 服务
2. 获取授权码

```
SMTP_HOST=smtp.qq.com
SMTP_PORT=587
SMTP_USERNAME=your@qq.com
SMTP_PASSWORD=QQ邮箱授权码
SMTP_FROM=PenyCounts <your@qq.com>
```

### Gmail

```
SMTP_HOST=smtp.gmail.com
SMTP_PORT=587
SMTP_USERNAME=your@gmail.com
SMTP_PASSWORD=App Password
SMTP_FROM=PenyCounts <your@gmail.com>
```

## AI 功能配置

注册登录后，进入「设置」页面配置 LLM：

### LM Studio（本地）

```
Provider: lm-studio
API URL: http://host.docker.internal:1234/v1/chat/completions
Model: 你的模型名称
```

> Docker 中访问宿主机的 LM Studio 使用 `host.docker.internal`

### OpenAI / 兼容 API

```
Provider: openai
API URL: https://api.openai.com/v1/chat/completions
API Key: sk-...
Model: gpt-4o-mini
```

配置完成后，使用底部快捷输入框或右侧 AI 聊天面板，用自然语言记账：

- "今天中午在食堂花了 25 元"
- "这个月花了多少钱？"
- "上个月餐饮类支出是多少？"

### AI 记账与核对

- **单笔账单**未发现重复时会直接入账，发起人可以在卡片上修改或撤销。发现可能重复时会先显示已有账单，核对后可以保留原记录，或勾选「确实是另一笔，仍然新增」。手工记账和截图录入保存时也会检查重复。
- **一次记多笔**时，发送「早餐 12，打车 28，给小林生日红包 200」会生成待确认卡片，每批最多 50 笔。可以逐笔调整，也可以接着说「第二笔改成 33」或「去掉第一笔」。只有发起人点击确认后才会入账。清空聊天会删除草稿和卡片，已入账的数据会保留。
- 在卡片上**撤销单笔或整批**时，关联的人情和分摊会同步撤销。如果有人在交易页等其他入口改过其中一笔，整批撤销会停止，避免覆盖后续修改。
- 同一商家最近两笔同方向账单的分类一致时，卡片会给出**分类建议**。点「记住分类」后，当前家庭的聊天记账和截图识别才会自动使用这条规则。聊天时明确指定的分类优先。可在「设置 → 商家分类规则」修改或删除规则。
- 点击查账结果中的**明细链接**，可按相同的日期、分类、人员等条件查看交易。点「退出查账」返回普通列表。

## MCP 接入

PenyCounts 在同一后端提供无状态 Streamable HTTP 服务 `/api/mcp`，无需另起进程或配置站内 LLM。更新已有部署时运行 `docker compose up -d --build backend frontend`，后端启动会自动应用 `009_mcp_tokens.sql` 和 `010_mcp_manage.sql`，无需清库。

1. 登录网页，切换到目标家庭，在 **设置 → MCP 接入** 为每个客户端分别创建令牌。默认「只读」；要记账选「查账和新增」；需要修改、删除时选「完整读写」。旧令牌不会自动升级，请新建令牌、替换环境变量并重启客户端。令牌只显示一次，有效期 90 天，服务端仅保存摘要。
2. 在启动客户端的环境中设置 `PENYCOUNTS_MCP_TOKEN`，值为令牌本身，不带 `Bearer `。例如在 zsh 运行 `read -rs 'PENYCOUNTS_MCP_TOKEN?粘贴令牌: ' && export PENYCOUNTS_MCP_TOKEN`，再从同一终端启动客户端。图形应用也需能读取该变量。不要把令牌发给模型、写入项目或放进 URL。
3. 从设置页复制对应配置，或把下面示例中的地址替换为实际地址并合并到已有配置。重启客户端，先问「查看 PenyCounts 绑定的家庭、今天的日期和支出分类」，确认账本无误后再记账。

### Cursor

在 `~/.cursor/mcp.json` 中配置。首次使用时核对服务地址，并在 Cursor 的 MCP 设置中批准启用；显示 `has not been approved` 表示还没授权客户端加载该服务。

```json
{
  "mcpServers": {
    "penycounts": {
      "url": "https://ledger.example.com/api/mcp",
      "headers": { "Authorization": "Bearer ${env:PENYCOUNTS_MCP_TOKEN}" }
    }
  }
}
```

### Codex

在 `~/.codex/config.toml` 中配置：

```toml
[mcp_servers.penycounts]
url = "https://ledger.example.com/api/mcp"
bearer_token_env_var = "PENYCOUNTS_MCP_TOKEN"
```

### Claude Code

在受信任项目根目录的 `.mcp.json` 中配置：

```json
{
  "mcpServers": {
    "penycounts": {
      "type": "http",
      "url": "https://ledger.example.com/api/mcp",
      "headers": { "Authorization": "Bearer ${PENYCOUNTS_MCP_TOKEN}" }
    }
  }
}
```

### 工具与权限

- `penycounts_get_context`：查看家庭、当前时间、分类树和人员。默认日期和时间按后端时区计算（Docker 的 `TZ` 默认为 `Asia/Shanghai`）。
- `penycounts_query_transactions`：如「查本月支出最大的 5 笔」。`start_date` 和 `end_date` 均含当日，`limit` 默认 100、最多 200；用 `next_offset` 作为下一页的 `offset`。合计覆盖全部匹配记录，按币种分开。
- `penycounts_get_statistics`：如「按月统计今年的人民币收支」「这个月谁分摊最多？」。
- `penycounts_query_social_gifts`：如「今年和小王之间收送红包各多少？」。数据较多时按日期或对方缩小范围。
- `penycounts_create_transaction`（需新增权限）：如「昨天午饭 36.50 元，小明和小李平摊」。每次调用一笔，默认 CNY。
- `penycounts_create_social_gift`（需新增权限）：如「小王结婚，随礼 600 元」。同一事务写入人情簿和账单，勿重复记普通支出。

新增会直接入账。建议保留客户端的写入审批。若返回 `possible_duplicate`，表示**本次没有入账**，客户端应向用户核实；仅在用户明确确认是另一笔后，用原参数和返回的 `confirm_duplicate` 重试。网络中断后先查账核对。

下列四个工具只对「完整读写」令牌开放，操作范围包含**同一家庭其他成员的记录**，不提供批量清空：

- `penycounts_update_transaction`：传 `transaction_id`（查询结果的 `id`）、`revision` 和需要修改的字段。可改收支方向、分类、子分类、金额、币种、日期、时间、地点、备注、分摊人员。改方向时需同时传新分类；地点、备注、子分类传 `""` 清空，人员传 `[]` 清空，关联人情需保留对方。
- `penycounts_update_social_gift`：传 `record_id`、`revision` 及要改的字段，如「把小王婚礼的随礼改成 800 元」。可改收送方向、对方、事由、关系、金额、币种、日期、备注及已记账人情的时间和形式。给仅有账单的导入记录补充事由或关系时，会关联人情簿，不重复记账。
- `penycounts_delete_transaction` / `penycounts_delete_social_gift`：第一次只传 `transaction_id` / `record_id`，返回 `confirmation_required` 和预览，此时没有删除。向用户展示预览并获得明确确认后，再传同一 ID 和 `confirm_delete` 确认码。删除任意一侧会同时删除关联账单、人情及分摊，无法撤销。

修改和删除都按单笔执行。修改时只提交需要变更的字段，使用最近查询、创建或修改结果的 `revision`。记录变更后旧版本和旧删除确认码失效，应重新查询、核对，不要自动重试。确认码用于校验预览是否仍有效，不能代替客户端的人工审批。

令牌只访问创建时的家庭，网页切换家庭不会更改其指向。切回原家庭即可在设置中撤销；退出家庭会自动撤销。客户端调用会把查询结果提供给其模型，请只授权可信客户端。

### 部署与排查

- 本机可用 `http://localhost:8080/api/mcp`（后端直连）或 `http://localhost/api/mcp`（默认 Docker）。远程请使用 HTTPS，`FRONTEND_URL` 设为实际对外访问的源（含协议和非默认端口），代理需保留 `Host`、`Authorization` 和 MCP 请求头。服务接受本机或 `FRONTEND_URL` 的主机名；请求带 `Origin` 时须匹配该源。
- `401`：确认环境变量已传入、令牌未过期或撤销，不能使用网页 JWT。`403`：核对域名、来源及反向代理。`406`：使用支持 Streamable HTTP 的客户端，请求须接受 `application/json, text/event-stream`。单次请求体上限 64 KiB。
- 后端回归：在 `backend/` 下将 `DATABASE_URL` 指向可创建数据库的**独立测试实例**，运行 `SQLX_OFFLINE=true cargo test --locked mcp -- --include-ignored`。

## 项目结构

```
PenyCounts/
├── frontend/                  # React 前端
│   ├── src/
│   │   ├── components/        # 组件
│   │   │   ├── ui/            # 基础 UI 组件
│   │   │   ├── layout/        # 布局组件
│   │   │   └── chat/          # AI 聊天组件
│   │   ├── pages/             # 页面
│   │   ├── services/          # API 请求
│   │   ├── stores/            # 状态管理
│   │   ├── types/             # 类型定义
│   │   └── utils/             # 工具函数
│   └── nginx.conf             # 生产环境 Nginx 配置
├── backend/                   # Rust 后端
│   ├── src/
│   │   ├── handlers/          # HTTP 路由处理
│   │   ├── services/          # 业务逻辑
│   │   ├── models/            # 数据模型
│   │   ├── middleware/        # JWT 认证
│   │   └── config.rs          # 配置
│   └── migrations/            # 数据库迁移
├── docker-compose.yml
├── Dockerfile.backend
├── Dockerfile.frontend
└── .env.example
```

## 账本导入和导出

- 交易 CSV 使用 UTF-8 编码。新版保留原有展示列，追加 `PenyCounts_v2` 列，保存交易标识、分类来源、成员分摊和关联人情。请保留这一列。向同一家庭重复导入同一份新版文件时，已存在的交易会跳过，不会覆盖后续修改。
- 跨家庭恢复时请先导入分类配置。不明确或缺失的新版分类会跳过，导入结果会列出前 100 条跳过原因。交易 CSV 只包含筛选范围内的交易及其关联信息，独立人情、预算、目标等不在其中。
- 旧文件需要「日期」「收支」「金额」表头，人员按英文逗号拆分，重复导入会新增记录。建议先在空家庭验证笔数、金额和人员分摊。
- 单次导入上限为 64 MiB。可直接向 `POST /api/transactions/import` 发送 `text/csv`，也支持原有的 JSON 请求体。大文件按完整 CSV 记录拆分，每份保留表头。

## API 文档

前后端请配套升级。使用默认家庭的写请求（包括聊天和报告流）须携带 `X-Family-Id`，值为页面加载时用户的 `default_family_id`。缺少时返回 422。读取请求可选带此头。若指定的家庭与当前有效家庭不一致，接口返回 409 和 `FAMILY_CHANGED`，客户端应保留未提交的内容，提示用户重新确认家庭。认证和明确指定家庭的管理接口无需此头。

| 模块 | 端点 | 说明 |
|------|------|------|
| 认证 | `POST /api/auth/register` | 注册 |
| | `POST /api/auth/login` | 登录 |
| | `GET /api/auth/verify-email` | 邮箱验证 |
| 分类 | `GET /api/categories` | 获取所有分类 |
| | `POST /api/categories` | 创建分类 |
| 交易 | `GET /api/transactions` | 交易列表（分页/筛选） |
| | `POST /api/transactions` | 创建交易 |
| 成员 | `GET /api/members` | 成员列表 |
| 人情 | `GET /api/social-gifts` | 人情往来列表 |
| 统计 | `GET /api/stats/monthly-trend` | 月度趋势 |
| | `GET /api/stats/category-breakdown` | 分类分析 |
| | `GET /api/stats/member-breakdown` | 人员分析 |
| | `GET /api/stats/social-summary` | 人情汇总 |
| AI | `POST /api/ai/chat` | AI 聊天（SSE 流式） |
| | `GET /api/ai/configs` | LLM 配置 |

## License

MIT
