# Proposal

## Why

TokenBall 已经通过 CLIProxyAPI 采集两个 ChatGPT Plus 账号的额度。让同机 Redline 直接读取这些快照，用户就能在任务看板上核对每个账号的 5 小时余量、周余量和各自的重置时间，省去重复登录和查询。

## What Changes

- 在 TokenBall 通用设置中增加默认关闭的 Redline 集成。用户选择要共享的 Codex 账号，查看本地服务状态和对应的匿名卡片 ID。
- 通过仅监听本机的 OpenUsage 兼容接口提供账号发现和单卡查询。为每个授权账号分配独立、稳定的具名卡片，读取已保存的 WHAM 快照。
- 对每个窗口分别传递使用量、上限、周期和重置时间。保留实际采集时间，对过期、缺失和异常数据给出明确状态。
- 提供 Redline 0.1.14 的接入和验证步骤。在看板核对两张卡片，并说明该版本对具名卡片显示 `login_unknown` 的原因。本期验收以额度展示为准，CPA 执行身份绑定及自动派单另行设计。

## Capabilities

### New Capabilities

- `redline-quota-sharing` 负责本机额度共享的授权、服务生命周期、OpenUsage 卡片协议和数据有效性。

### Modified Capabilities

无。

## Impact

- Rust 后端涉及 `src-tauri/src/integrations`、存储读取、Tauri 命令、应用状态和启动流程。配置沿用 SQLite 的 `settings`，新增本地只读 HTTP 监听。
- Vue 前端涉及通用设置、类型和 Tauri 服务绑定。接入说明覆盖端口冲突、账号映射和过期排查。
- 外部依赖为 Redline 0.1.14 的 OpenUsage Limits 接口。账号身份、凭据和上游同步由 TokenBall 管理，Redline 只接收用户选中的额度字段。
