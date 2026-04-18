## ADDED Requirements

### Requirement: Operator can run a preflight check before accepting callbacks

系统 MUST 提供一条可重复执行的预检路径，让操作者在接入真实飞书消息回调前确认关键依赖可用。

#### Scenario: Preflight succeeds

- **WHEN** 操作者执行预检
- **THEN** 系统验证数据库可访问、仓库配置可加载、目标仓库路径存在、Codex 账号状态可用
- **THEN** 系统输出可用于继续联调的成功结论

#### Scenario: Preflight finds invalid configuration

- **WHEN** 操作者执行预检且存在缺失或错误配置
- **THEN** 系统输出逐项失败原因
- **THEN** 系统给出可执行的修复建议，而不是只返回通用异常

### Requirement: Repository includes a documented smoke test path

仓库 MUST 提供一套最小 smoke test 步骤，覆盖从飞书话题诊断到继续修复的关键链路。

#### Scenario: Operator follows smoke test guide

- **WHEN** 操作者按仓库文档执行 smoke test
- **THEN** 文档包含诊断成功、修复成功以及失败提示三类验证步骤
- **THEN** 操作者可以据此判断当前环境是否适合日常使用
