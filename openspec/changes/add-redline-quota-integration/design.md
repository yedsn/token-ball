# Design

## Context

TokenBall 的 `commands/quota.rs` 负责同步 CPA。`providers/cliproxy/wham.rs` 将主额度写为 `5h` 和 `7d`，模型附加额度也可能有相同周期。`storage/repository.rs` 的 `replace_connection_accounts` 分步删除并重建记录，`load_accounts_with_collection_times` 分次读取账号和窗口。共享接口需要避免在这两组操作交错时拼出错误的快照。

Redline 0.1.14 的 `ListCards` 查询整个 Codex 家族，`FetchCard` 精确读取配置的卡片。`RunLoginUnknown` 允许显示具名卡片的额度，同时暂停该卡片的任务。见 [卡片解析](https://github.com/croutoncreations/redline/blob/v0.1.14/internal/openusage/card.go)、[协议结构](https://github.com/croutoncreations/redline/blob/v0.1.14/internal/openusage/limits.go) 和 [登录校验](https://github.com/croutoncreations/redline/blob/v0.1.14/internal/config/accounts.go#L160)。

## Goals / Non-Goals

**目标**

用户在 TokenBall 选择账号后，可以在 Redline 将卡片逐一关联到具体的 Plus 账号，验证两个周期的余量、重置时间和时效。HTTP 查询成本只涉及本地读取。

**范围外**

CPA 凭据分发、Codex CLI 执行身份绑定、任务迁移与派单、修改 Redline 配置、通用 OpenUsage 全协议实现和跨设备服务。

## Decisions

### 1. 由 TokenBall 提供具名卡片

在 `src-tauri/src/integrations/redline` 内提供 OpenUsage Limits 的只读子集。独立 SQLite 转发进程需要额外管理启动顺序与数据路径，直接查询 CPA 会重复采集。内置服务可以复用当前数据库、设置和应用生命周期。

| GET 路径 | 结果 |
| --- | --- |
| `/v1/limits/codex` | 返回所有已授权的具名卡片。没有可共享账号时返回 200 和空 `providers` |
| `/v1/limits/codex@<id>` | 返回同一信封中对应的一张卡片。未知或已取消授权返回 404 |

家族名 `codex` 仅作发现路径。旧接口 `/v1/usage/codex` 需要默认登录对应的 `providerId=codex`，在双账号环境中无法推断身份，返回 404。Redline 账号显式设置 `usage_source=openusage`、`openusage_url` 和 `openusage_card`。发现后需在 Redline 中添加卡片，原有 `codex-main` 的登录错误单独显示。

### 2. 选择账号时绑定身份

`ManagementView.vue` 中在 PhoneBox 设置附近新增独立的 Redline 设置组件。通过 `services/tauri.ts` 读取候选账号、保存配置及查询运行状态。展示本机可辨识的实例和账号名称、卡片 ID、实际地址、最近请求时间及错误。用户可复制地址和卡片 ID，本机测试请求仅访问发现接口。

在 SQLite `settings` 中独立保存开关、端口和选择范围。以现有稳定账号 ID（含 CPA 连接维度）及 ChatGPT 账号身份的摘要确定绑定，复用 SHA-256 和 hex 依赖。对外使用 `codex@` 加摘要前八位小写十六进制，符合 Redline 的卡片格式。持久化完整摘要用于校验。若截断冲突则拒绝新增冲突绑定并提示，保留原绑定。账号重排、备注修改和重启均沿用同一 ID。身份缺失或同一 CPA 槽位换号时停止该卡片的共享，提示用户重新选择。新增账号默认未选中。

### 3. 固定一次读取得到的快照版本

沿用 PhoneBox 读取实际 `collected_at` 的口径。在存储层用同一条只读联表查询取得共享所需的连接状态、账号、快照及其窗口，按 `snapshot_id` 分组。复用已有数据转换和周期校验。把连接级账号替换的删除、插入及窗口写入放进一个 SQLx 事务，写入失败回滚。这样并发读取只见上一次或新一次完整提交，避免刷新间隙误判账号被撤销。已禁用或删除的连接在查询时排除。

### 4. 按 Redline 解析方式构造响应

信封使用 `schema=openusage.limits.v1`、`generatedAt`、`providers` 和 `errors`。每张卡片包含标准化套餐名、`fetchedAt`、`stale` 和 `resources`。错误仅含卡片 ID 及固定原因。时间统一使用 RFC 3339 UTC。

| TokenBall 主窗口 | 资源键 | windowSeconds | 值 |
| --- | --- | ---: | --- |
| `5h` | `session` | 18000 | `limit=100`，`used` 取已用百分比 |
| `7d` | `weekly` | 604800 | `limit=100`，`used` 取已用百分比 |

只选来源为 `chatgpt.wham_usage` 的活跃主窗口，按精确名称和周期校验，排除同周期的附加模型额度。每项带独立 `resetsAt` 和 `remaining=100-used`。Redline 从 `used/limit` 计算余量。优先用有效的 `used`，仅在该字段缺失且剩余百分比有效时反推。真实 0 和 100 均为有效值。

`fetchedAt` 采用 SQLite 的采集时间，`generatedAt` 记录响应时间。复用 PhoneBox 过期规则，有效期为 `max(300, 同步间隔秒数 + 已启用的最大随机延迟秒数 + 300)`。连接异常、账号异常、采集时间超前超过 300 秒、超期或任一重置时间已到，标记 `stale=true`。额度耗尽本身是有效读数。缺失采集时间、主窗口缺失或冲突、数值非法或缺少重置时间时，仅返回该卡的过期状态和错误，省略无效数据。Redline 可能将此卡显示为读取失败。其他卡继续正常返回。

### 5. 管理监听生命周期

使用 Tauri 异步运行时与精简的 axum HTTP 路由，Tokio 启用所需网络特性。只绑定 `127.0.0.1`，默认端口 6736，可改端口。限制 Host 为本机监听地址，拒绝跨站浏览器来源，关闭跨域授权，响应使用 `Cache-Control: no-store`。采用专用字段白名单，屏蔽邮箱、原始标识、上游地址、凭据、日志和数据库错误细节。

在 `AppState` 内串行管理设置保存、启动与关闭。启用或换端口时先验证并尝试绑定，再提交设置并切换监听。持久化失败释放新端口，旧配置继续生效。关闭或撤销授权后，已有连接的后续请求也检查最新授权。退出时释放监听，重启时按保存值恢复。若启动时端口被占用，设置页显示失败和重试入口，额度同步继续运行。

## Risks / Trade-offs

- **时效阈值不同** → 例如同步间隔 600 秒、随机延迟 60 至 600 秒时，TokenBall 的有效期为 25 分钟，Redline 的 15 分钟阈值可能提前触发。接入说明给出两种可选调整，缩短同步间隔或将 Redline 的 `max_snapshot_age` 调至 25 分钟。
- **本机进程可访问监听端口** → 默认关闭、显式选择账号、最小字段输出，在设置页说明本机读取范围。
- **卡片能读取但调度暂停** → 指引分别检查 `Usage` 数值与 `login_unknown`。自动派单需要后续验证实际执行身份。

## Migration Plan

1. 旧安装缺少集成设置时按关闭处理。用户启用后先在 TokenBall 测试发现接口。
2. 在 Redline 0.1.14 使用 `redline account discover codex` 或自定义地址的发现接口取得卡片 ID，逐张绑定后核对 `Usage`。联调使用独立测试配置并关闭自动派单。
3. 回退时关闭集成并在 Redline 停用新增卡片。额度存储沿用原表结构，历史记录由各应用自行保留。
