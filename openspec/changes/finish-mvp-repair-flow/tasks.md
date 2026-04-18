## 1. Repair isolation

- [x] 1.1 设计并实现 repair 模式的隔离工作区管理方式
- [x] 1.2 让 orchestrator 在 repair 模式下切换到隔离工作区执行 Codex
- [x] 1.3 为工作区创建失败、仓库状态异常等情况补充明确的飞书回复

## 2. Run audit

- [x] 2.1 扩展 SQLite 存储结构，记录运行模式、执行路径、摘要和状态
- [x] 2.2 调整继续修复逻辑，优先使用最近一次有效运行上下文
- [x] 2.3 为运行记录和绑定逻辑补充最小单元测试

## 3. Operator readiness

- [x] 3.1 增加 preflight / self-check 入口，校验仓库配置、数据库和 Codex 账号状态
- [x] 3.2 编写本地联调 smoke test 步骤，覆盖诊断、继续修复和失败提示路径
- [x] 3.3 更新 README 和示例配置，说明修复模式安全边界与联调方式
