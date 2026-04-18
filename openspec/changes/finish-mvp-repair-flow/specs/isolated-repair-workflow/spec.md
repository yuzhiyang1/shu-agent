## ADDED Requirements

### Requirement: Repair runs in an isolated workspace

当操作者明确触发修复模式时，系统 MUST 在目标仓库对应的隔离工作区内执行 Codex 写入任务，而不是直接在主工作区中运行。

#### Scenario: Enter repair mode with an existing diagnosis context

- **WHEN** 同一飞书话题已经存在可继续使用的 Codex 线程上下文，且操作者显式发送“继续修复”类指令
- **THEN** 系统在与该话题绑定的隔离工作区中启动 Codex repair 任务
- **THEN** 系统保留原始仓库路径与隔离工作区路径之间的映射关系

#### Scenario: Isolated workspace cannot be prepared

- **WHEN** 修复模式需要的隔离工作区创建或初始化失败
- **THEN** 系统 MUST 放弃本次写入执行
- **THEN** 系统 MUST 返回明确说明原因和下一步处理建议的飞书回复

### Requirement: Repair remains opt-in

系统 MUST 继续保持修复模式显式开启和显式触发的安全边界。

#### Scenario: Repair requested while repair mode is disabled

- **WHEN** 操作者发送“继续修复”类指令，但 `SHU_ENABLE_REPAIR` 未开启
- **THEN** 系统 MUST 不执行任何写入任务
- **THEN** 系统 MUST 回复如何开启修复模式
