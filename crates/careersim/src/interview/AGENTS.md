# AGENTS.md — interview 模块

> 适用于 `src/interview.rs` 与 `src/interview/`。

- `interview` 负责阶段编排：组合 `ApplicationService`、`ResumeService`、`SessionService` 与 `AgentLoop`，完成简历初筛单回合评估、面试开场提问、对话/评估回合与候选人阶段推进决策。
- `interview.rs` 只声明子模块并重导出稳定视图与服务类型；`model.rs` 定义面试视图与领域错误，`brief.rs` 构造 `TurnContext` 简报与 `OfferPolicy`，`service.rs` 负责用例编排。
- `interview` 不直接访问 PostgreSQL、对象存储或模型供应商 SDK，也不依赖 HTTP 类型；候选人回答边界与编排前置状态守卫在 `service.rs` 完成，不复制到 HTTP handler，会话锁内阶段一致性、评估/Offer 校验与投递游标校验仍由 `agent`、`pipeline` 与 `application` 承担。
- `start_stage` 保持幂等：对话阶段仅在未完成且无有效开场时生成系统开场提问；无对话的 `HrScreen`（简历初筛）阶段在未完成时执行单回合模型书面评估，且 `needs_opening` 恒为 `false`。`start_stage` 与 `submit_turn` 均透传取消令牌并将取消映射为 `InterviewError::Cancelled`；`submit_turn` 校验候选人输入边界并拒绝无对话阶段的作答请求。
- 非末阶段评估通过后停留在当前阶段并进入待决态；`decide_stage_transition` 经 `AgentLoop` 会话锁写入 `StageTransitionDecided` 后再同步 `Application`（接受推进 `stage_position`，拒绝置为 `withdrawn`）。
- 读、开场、回合与决策入口统一执行 `reconcile_application`，以不可变 `session_events` 自愈跨表写入中断后的 `Application` 状态。
- 简报投影不得读取附件原文；简历已软删除时降级为占位摘要，不阻断进行中的流程；实习岗不将目录日薪直接套用为月薪与 12..=24 月 Offer 策略。
- 阶段对话投影隐藏 `UserMessageSource::System`、空回复与评估回合内误回的纯文本，历史阶段复盘按 `StagePosition` 切分，禁止查看未到达的未来阶段。
- `tracing` 必须 `skip` `user`、候选人回答 `content`、简报/简历摘要与 `TurnContext`，仅记录 ID、阶段位置、分数和结果分类等受控字段。
- 行为覆盖通过完整 HTTP 路由测试（`http/application_routes/tests.rs`）与 PostgreSQL 集成测试（`tests/postgres_interview.rs`）验证。
