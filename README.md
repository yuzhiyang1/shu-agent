# Shu Agent

`枢` 是一个面向开发工作流的个人 Rust 助手。当前 MVP 聚焦于飞书报 bug 场景：
你在飞书话题里 @ 机器人，`枢` 读取话题上下文，调用本地 Codex 对指定仓库做诊断，
再把结论回复到飞书里。

## 当前能力

- 飞书事件订阅回调接入
- 读取话题根消息和回帖，拼装 bug 上下文
- 按 `chat_id + 关键词` 路由到本地仓库
- 通过 Codex app-server 在本地仓库内执行诊断
- 将 `chat_id + thread_key -> repo_path + codex_thread_id` 持久化到 SQLite
- 支持在同一话题里显式发送“继续修复”，复用上一次有效 Codex 线程上下文
- repair 模式默认在隔离工作区中运行，不直接写主工作区
- 提供 `preflight` 自检入口，用于在联调前检查关键依赖

## 安全边界

- 默认只做诊断，不修改文件
- 只有在设置 `SHU_ENABLE_REPAIR=true` 后，且你在飞书里明确发出“继续修复 / 帮我修复”之类指令时，才会进入修复模式
- repair 模式不会直接写原仓库，而是写入与话题绑定的隔离工作区
- 第一版不会自动清理隔离工作区，便于你反复继续修复和手工检查

## 仓库结构

- `apps/bot-server`: Axum HTTP 服务，接收飞书回调
- `crates/feishu`: 飞书事件解析、线程读取、消息回复
- `crates/orchestrator`: 业务编排，负责意图判断、仓库路由、状态存储
- `crates/codex-runner`: 以编程方式调用 Codex app-server
- `crates/store`: SQLite 本地状态存储

## MVP 流程

1. 接收飞书消息事件
2. 拉取当前话题的完整上下文
3. 根据 `repos.toml` 解析应检查的本地仓库
4. 调用 Codex 在仓库内执行诊断
5. 把 Codex 线程绑定写入 SQLite
6. 将诊断摘要回复到飞书
7. 如果后续明确发出“继续修复”，则在同一 Codex 线程上下文上继续处理

## 本地启动

1. 复制 `.env.example` 为 `.env`
2. 复制 `config/repos.example.toml` 为 `config/repos.toml`
3. 按实际情况填写飞书应用配置、本地仓库路径和 Codex 账号环境
4. 先执行预检：`cargo run -p bot-server -- preflight`
5. 启动服务：`cargo run -p bot-server`

## 配置说明

- `SHU_CODEX_COMMAND`: 默认使用 `npx -y @openai/codex@0.121.0 app-server`
- `SHU_ENABLE_REPAIR`: 是否允许显式进入修复模式，默认 `false`
- `SHU_REPO_CONFIG`: 仓库路由配置文件路径
- `SHU_WORKTREE_ROOT`: repair 隔离工作区根目录；为空时自动落到本机默认数据目录

## Preflight

启动前可以先运行：

`cargo run -p bot-server -- preflight`

它会检查：

- SQLite 是否可访问
- `repos.toml` 是否能加载
- 每个配置仓库路径是否存在
- 开启 repair 时，每个仓库是否满足 Git 隔离工作区要求
- Codex CLI 账号是否可用

## Smoke Test

建议第一次联调按下面顺序做：

1. 执行 `cargo run -p bot-server -- preflight`
2. 启动服务 `cargo run -p bot-server`
3. 在飞书话题里 `@枢` 发送 bug 描述，确认能收到第一轮诊断回复
4. 在同一话题里发送“继续修复”，确认回复中出现隔离工作区路径
5. 到本地检查 `SHU_WORKTREE_ROOT` 下对应话题目录，确认修改发生在隔离工作区而不是原仓库
6. 发送一个故意失败的场景做回归，例如关闭 `SHU_ENABLE_REPAIR` 后再次发送“继续修复”，确认飞书里收到明确失败提示
