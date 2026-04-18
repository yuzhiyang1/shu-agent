## ADDED Requirements

### Requirement: System records run metadata for diagnosis and repair

系统 MUST 为每次诊断或修复执行保存最小但足够的运行元数据，以支持后续追踪、继续处理和问题排查。

#### Scenario: Diagnosis run completes

- **WHEN** 一次诊断执行完成
- **THEN** 系统保存该次运行的模式、仓库路径、Codex 线程标识、摘要和时间信息

#### Scenario: Repair run completes in isolated workspace

- **WHEN** 一次修复执行完成
- **THEN** 系统保存该次运行的模式、原始仓库路径、实际执行路径、Codex 线程标识、摘要和时间信息

### Requirement: Continue-repair uses the latest valid run context

系统 MUST 在继续修复时优先使用该话题最近一次有效的运行上下文，而不是仅依赖最初绑定信息。

#### Scenario: Continue repair after a prior repair run

- **WHEN** 同一话题已经存在成功完成的修复运行记录
- **THEN** 系统基于最近一次有效运行记录选择要复用的 Codex 线程和执行路径
- **THEN** 系统避免回退到过期或不一致的上下文
