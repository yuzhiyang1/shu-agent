## Why

`枢` 当前已经能完成飞书话题诊断，并支持在同一话题里显式触发“继续修复”。但修复模式仍然直接写主工作区，没有隔离环境、缺少执行审计信息，也没有一套标准的联调自检路径，这会让日常使用风险偏高。

现在进入 OpenSpec 流程，是为了把 MVP 从“能跑”推进到“能放心日常使用”，并把后续实现拆成可跟踪、可验证、可继续迭代的任务。

## What Changes

- 为修复模式增加隔离工作区，避免直接写入主仓库工作目录
- 为诊断 / 修复执行过程增加可持久化的运行元数据，便于后续继续修复和排查问题
- 增加一套启动前自检与联调验证路径，让操作者能在接入飞书回调前确认配置是否完整
- 补充面向个人使用场景的操作文档和 smoke test 流程

## Capabilities

### New Capabilities

- `isolated-repair-workflow`: 在进入修复模式时使用隔离工作区执行 Codex 写入任务
- `repair-run-audit`: 持久化记录诊断 / 修复运行的关键元数据，支持后续追踪与继续处理
- `operator-readiness`: 提供启动前校验与联调验证路径，降低接入飞书回调时的试错成本

### Modified Capabilities

- None

## Impact

- Affected code: `crates/orchestrator`, `crates/store`, `crates/codex-runner`, `apps/bot-server`
- Likely new code: Git worktree helper module or crate, preflight check entrypoint, storage schema extension
- Operational impact: repair mode safety boundary changes, startup / rollout checklist changes
