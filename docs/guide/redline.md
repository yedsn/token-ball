# Redline 本机额度共享

TokenBall 可以把已经从 CLIProxyAPI 采集的 Codex 额度，以 OpenUsage Limits 格式提供给同一台电脑上的 Redline。共享服务只读取 TokenBall 的 SQLite 快照，不会因为 Redline 的轮询再次请求 CLIProxyAPI。

## 启用

1. 打开 TokenBall 的设置和常规页面。
2. 在 Redline 本机额度服务中选择需要共享的 Codex 账号。
3. 保持默认端口 `6736`，启用服务并保存。
4. 点击测试接口确认 TokenBall 能读取当前快照。
5. 在 Redline 中使用 `account discover codex`，再把每张具名卡片添加到对应账号。

TokenBall 只监听 `127.0.0.1`。接口是只读的，服务不会接受额度刷新、配置修改或任务启动请求。

## 卡片和额度

每个已选择的 CPA Codex 账号会得到一个稳定的匿名卡片 ID，例如 `codex@12ab34cd`。卡片 ID 不包含邮箱、管理 Key、上游地址或原始账号标识。

`/v1/limits/codex` 返回所有已共享卡片。`/v1/limits/codex@<id>` 返回一张卡片。5 小时窗口映射为 `session`，7 天窗口映射为 `weekly`。每个窗口带有自己的剩余比例和 `resetsAt`。

## 数据时效

TokenBall 使用实际 CPA 采集时间。共享数据会在同步间隔、随机延迟上限和 5 分钟宽限期之后标记为 `stale`。连接异常、账号异常、缺少主窗口或重置时间也会使对应卡片标记为过期。额度为 0 仍然是有效数据。

如果 TokenBall 的同步间隔为 10 分钟，并启用了最多 10 分钟的随机延迟，Redline 的 `max_snapshot_age` 应至少设置为 25 分钟。也可以缩短 TokenBall 的同步间隔。

## Redline 0.1.14 的限制

Redline 可以显示具名卡片的额度，但非默认 Codex 登录可能显示 `login_unknown` 并暂停自动派单。这表示额度读取成功，但 Redline 还不能证明启动的 Codex CLI 使用了同一个登录身份。

本集成不负责把任务绑定到 CPA 的 `auth_index`，也不负责在账号之间迁移任务。启用自动派单前，请先在 Redline 的 Usage 页面核对每张卡片和实际 Codex 执行身份。

## 停用和回退

取消账号选择并保存后，该卡片会从发现结果移除，旧卡片查询返回 404。停用服务会释放 6736 端口。Redline 中可以停用对应账号或删除已添加的卡片，不会影响 TokenBall 的 CPA 额度采集。
