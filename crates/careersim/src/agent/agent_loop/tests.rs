//! AgentLoop 测试：绑定与首阶段、阶段推进、评估轮、修复与取消（plan/02 §6/§7/§8）。

use std::{sync::Arc, time::Duration};

fn position_for_test(name: &str) -> u16 {
    match name {
        "hr" | "hr_screen" | "tech_0" => 0,
        "exam" | "tech_1" => 1,
        "tech_2" | "offer_1" => 2,
        "offer" => 1,
        "tech_round_1" => 1,
        "ghost" | "missing" => 99,
        _ => 0,
    }
}

use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{AgentLoop, LoopConfig, LoopError};
use crate::{
    agent::{
        context::{DefaultContextBuilder, StageBrief, TurnContext},
        message::Message,
        session::{
            Session, SessionBinding, SessionEventKind, SessionService, StageRef,
            StoreSessionService, ToolStatus, TurnEndReason, TurnId, event_turn_id,
        },
        tool::{ToolCall, ToolRegistry, testing::FakeTool},
    },
    llm::{
        client::{ChatResponse, TokenUsage, ToolChoice},
        mock::MockLlmClient,
    },
    pipeline::{
        model::{OfferPolicy, PipelineDefinition, StageDefinition, StageKind, StageOutcome},
        rubric::{EvaluationRubric, RubricDimension, Score},
    },
    store::MemorySessionStore,
};

const APPLICATION_ID: &str = "11111111-1111-1111-1111-111111111111";

struct Harness {
    agent: AgentLoop,
    sessions: Arc<dyn SessionService>,
    llm: Arc<MockLlmClient>,
}

fn harness(responses: Vec<ChatResponse>) -> Harness {
    harness_with(responses, ToolRegistry::new(), 8)
}

fn harness_with(responses: Vec<ChatResponse>, tools: ToolRegistry, max_steps: usize) -> Harness {
    let llm = Arc::new(MockLlmClient::new(responses));
    let sessions = Arc::new(StoreSessionService::new(
        Arc::new(MemorySessionStore::new()),
    ));
    let agent = AgentLoop::new(
        llm.clone(),
        Arc::new(DefaultContextBuilder),
        Arc::new(tools),
        sessions.clone(),
        LoopConfig { max_steps },
    );
    Harness {
        agent,
        sessions,
        llm,
    }
}

fn binding() -> SessionBinding {
    SessionBinding::ApplicationStage {
        application_id: APPLICATION_ID.parse().unwrap(),
    }
}

fn stage_ref(key: &str, kind: StageKind) -> StageRef {
    StageRef {
        position: position_for_test(key),
        kind,
    }
}

fn initial() -> StageRef {
    stage_ref("tech_0", StageKind::TechInterview)
}

fn screening_initial() -> StageRef {
    stage_ref("hr_screen", StageKind::HrScreen)
}

fn offer_initial() -> StageRef {
    stage_ref("offer", StageKind::Offer)
}

fn rubric() -> EvaluationRubric {
    EvaluationRubric {
        pass_score: Score::new(60).unwrap(),
        dimensions: vec![
            RubricDimension {
                key: "clarity".to_owned(),
                label: "表达".to_owned(),
                weight: 50,
                criteria: "表达是否清晰".to_owned(),
            },
            RubricDimension {
                key: "match".to_owned(),
                label: "匹配".to_owned(),
                weight: 50,
                criteria: "与岗位是否匹配".to_owned(),
            },
        ],
    }
}

fn stage(key: &str, kind: StageKind, min_rounds: u8, max_rounds: u8) -> StageDefinition {
    StageDefinition {
        position: position_for_test(key),
        kind,
        title: "测试阶段".to_owned(),
        min_rounds,
        max_rounds,
        rubric: rubric(),
    }
}

/// tech_0 + offer 两阶段对话流水线；offer 阶段固定 1..=2 轮。
fn pipeline(min_rounds: u8, max_rounds: u8) -> PipelineDefinition {
    PipelineDefinition::parse(vec![
        stage("tech_0", StageKind::TechInterview, min_rounds, max_rounds),
        stage("offer", StageKind::Offer, 1, 2),
    ])
    .unwrap()
}

fn screening_pipeline() -> PipelineDefinition {
    PipelineDefinition::parse(vec![
        stage("hr_screen", StageKind::HrScreen, 0, 0),
        stage("offer", StageKind::Offer, 1, 2),
    ])
    .unwrap()
}

fn offer_policy() -> OfferPolicy {
    OfferPolicy {
        city: "杭州".to_owned(),
        salary_min: Some(10_000),
        salary_max: Some(30_000),
        months: Some(12),
        deadline_days: 7,
    }
}

fn turn_ctx(pipeline: PipelineDefinition, key: &str) -> TurnContext {
    let key = position_for_test(key);
    let stage = pipeline.get(key).unwrap().clone();
    TurnContext {
        stage,
        pipeline,
        brief: StageBrief::default(),
        prior: Vec::new(),
        offer_policy: offer_policy(),
    }
}

fn valid_args() -> String {
    json!({
        "dimensions": [
            {"key": "clarity", "score": 70, "note": "表达清晰"},
            {"key": "match", "score": 80, "note": "匹配良好"}
        ],
        "summary": "候选人整体表现不错"
    })
    .to_string()
}

fn invalid_args() -> String {
    json!({
        "dimensions": [
            {"key": "clarity", "score": 70, "note": "表达清晰"}
        ],
        "summary": "缺少 match 维度"
    })
    .to_string()
}

fn valid_offer_args() -> String {
    json!({
        "dimensions": [
            {"key": "clarity", "score": 70, "note": "表达清晰"},
            {"key": "match", "score": 80, "note": "匹配良好"}
        ],
        "summary": "双方达成一致",
        "offer": {"baseSalary": 20_000, "months": 12, "bonus": "年终两个月"}
    })
    .to_string()
}

fn reply(content: &str) -> ChatResponse {
    ChatResponse {
        content: content.to_owned(),
        tool_calls: Vec::new(),
        usage: Some(TokenUsage {
            input_tokens: 12,
            output_tokens: 4,
        }),
    }
}

fn tool_reply(call_id: &str, name: &str, arguments: &str) -> ChatResponse {
    ChatResponse {
        content: String::new(),
        tool_calls: vec![ToolCall {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            arguments: arguments.to_owned(),
        }],
        usage: None,
    }
}

fn turn_kinds(session: &Session, turn_id: TurnId) -> Vec<&SessionEventKind> {
    session
        .events
        .iter()
        .filter(|event| event_turn_id(&event.kind) == Some(turn_id))
        .map(|event| &event.kind)
        .collect()
}

async fn wait_for_requests(llm: &MockLlmClient, count: usize) {
    for _ in 0..200 {
        if llm.requests().len() >= count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("mock model was not called");
}

#[tokio::test]
async fn creates_sessions_with_binding_and_initial_stage() {
    let harness = harness(Vec::new());
    let session = harness.sessions.create(binding(), initial()).await.unwrap();

    assert_eq!(session.binding, binding());
    assert_eq!(session.current_stage, initial());
    assert_eq!(session.events.len(), 1);
    assert!(matches!(
        &session.events[0].kind,
        SessionEventKind::SessionMeta {
            session_id,
            binding: event_binding,
            initial_stage,
        } if *session_id == session.id
            && *event_binding == binding()
            && *initial_stage == initial()
    ));
}

#[tokio::test]
async fn stage_mismatch_is_rejected_without_writing_events() {
    let harness = harness(vec![reply("不应被调用")]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    // 上下文声称处于 offer 阶段，而会话仍在 tech_0。
    let ctx = turn_ctx(pipeline(1, 4), "offer");

    let result = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await;

    assert!(matches!(result, Err(LoopError::StageMismatch { .. })));
    assert!(harness.llm.requests().is_empty());

    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(session.events.len(), 1);
    assert_eq!(session.current_stage, initial());
}

#[tokio::test]
async fn stage_kind_change_on_same_position_is_rejected() {
    let harness = harness(vec![reply("不应被调用")]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    // 流水线版本把位置 0 的阶段从 tech_interview 改成 exam：
    // position 相同但 kind 不同，事件 kind 必须与实际所用 rubric 一致，必须拒绝。
    let changed = PipelineDefinition::parse(vec![
        stage("tech_0", StageKind::Exam, 1, 4),
        stage("offer", StageKind::Offer, 1, 2),
    ])
    .unwrap();
    let ctx = turn_ctx(changed, "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await;

    assert!(matches!(result, Err(LoopError::StageMismatch { .. })));
    assert!(harness.llm.requests().is_empty());
}

#[tokio::test]
async fn plain_turn_records_lifecycle_usage_and_context() {
    let harness = harness(vec![reply("你好，请介绍一下你的项目经历。")]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.reason, TurnEndReason::Done);
    assert_eq!(result.steps, 1);
    assert_eq!(result.output, "你好，请介绍一下你的项目经历。");
    assert!(result.error.is_none());
    assert!(result.stage_completion.is_none());

    let requests = harness.llm.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    // 无业务工具时，工具列表只有控制动作。
    assert_eq!(
        request
            .tools
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>(),
        vec!["complete_stage"]
    );
    assert_eq!(request.tool_choice, ToolChoice::Auto);
    assert_eq!(request.temperature, None);
    assert_eq!(request.max_tokens, None);

    // 系统提示完全静态：含轮次规则，不含“当前为第”。
    match &request.messages[0] {
        Message::System { content } => {
            assert!(content.contains("轮次规则"));
            assert!(!content.contains("当前为第"));
        }
        _ => panic!("first message should be the system prompt"),
    }
    // 用户消息尾部附轮次注。
    match request.messages.last().unwrap() {
        Message::User { content } => {
            assert!(content.starts_with("你好"));
            assert!(content.ends_with("系统提示：当前为第 1 轮；本阶段至少 1 轮、至多 4 轮。"));
        }
        _ => panic!("last message should be the annotated user message"),
    }

    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(
        turn_kinds(&session, TurnId(1)),
        vec![
            &SessionEventKind::TurnStarted { turn_id: TurnId(1) },
            &SessionEventKind::UserMessage {
                turn_id: TurnId(1),
                content: "你好".to_owned(),
                source: crate::agent::UserMessageSource::User,
            },
            &SessionEventKind::AssistantMessage {
                turn_id: TurnId(1),
                content: "你好，请介绍一下你的项目经历。".to_owned(),
                tool_calls: Vec::new(),
                usage: Some(TokenUsage {
                    input_tokens: 12,
                    output_tokens: 4,
                }),
            },
            &SessionEventKind::TurnEnded {
                turn_id: TurnId(1),
                reason: TurnEndReason::Done,
                steps: 1,
                error: None,
            },
        ]
    );
    assert_eq!(session.last_seq, 4);
    assert!(session.dangling_turn().is_none());
}

#[tokio::test]
async fn evaluation_succeeds_and_appends_batch_in_order() {
    let harness = harness(vec![tool_reply(
        "call_eval",
        "complete_stage",
        &valid_args(),
    )]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.reason, TurnEndReason::Done);
    let completion = result.stage_completion.expect("stage should complete");
    assert_eq!(completion.turn_id, TurnId(1));
    assert_eq!(completion.record.stage_position, initial().position);
    assert_eq!(completion.record.stage_kind, StageKind::TechInterview);
    assert_eq!(completion.record.evaluation.total.value(), 75);
    assert!(completion.record.evaluation.passed);
    assert_eq!(
        completion.outcome,
        StageOutcome::Advance {
            next_stage_position: position_for_test("offer"),
            next_stage_kind: StageKind::Offer,
        }
    );

    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(session.current_stage, initial());
    assert!(session.stage_completed);
    let pending = session
        .pending_transition
        .as_ref()
        .expect("passed non-final stage should enter pending decision");
    assert_eq!(pending.next_stage_position, position_for_test("offer"));
    assert_eq!(pending.next_stage_kind, StageKind::Offer);
    assert_eq!(
        turn_kinds(&session, TurnId(1)),
        vec![
            &SessionEventKind::TurnStarted { turn_id: TurnId(1) },
            &SessionEventKind::UserMessage {
                turn_id: TurnId(1),
                content: "你好".to_owned(),
                source: crate::agent::UserMessageSource::User,
            },
            &SessionEventKind::AssistantMessage {
                turn_id: TurnId(1),
                content: String::new(),
                tool_calls: vec![ToolCall {
                    call_id: "call_eval".to_owned(),
                    name: "complete_stage".to_owned(),
                    arguments: valid_args(),
                }],
                usage: None,
            },
            &SessionEventKind::ToolResult {
                turn_id: TurnId(1),
                tool_call_id: "call_eval".to_owned(),
                status: ToolStatus::Ok,
                output: "{\"accepted\":true}".to_owned(),
            },
            &SessionEventKind::TurnEnded {
                turn_id: TurnId(1),
                reason: TurnEndReason::Done,
                steps: 1,
                error: None,
            },
            &SessionEventKind::StageCompleted {
                turn_id: TurnId(1),
                stage_position: position_for_test("tech_0"),
                stage_kind: StageKind::TechInterview,
                evaluation: completion.record.evaluation.clone(),
                outcome: StageOutcome::Advance {
                    next_stage_position: position_for_test("offer"),
                    next_stage_kind: StageKind::Offer,
                },
            },
        ]
    );

    // 对话轮请求保持自动模式（本回合未达到 max_rounds）。
    let requests = harness.llm.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].tool_choice, ToolChoice::Auto);
    assert_eq!(requests[0].temperature, None);
}

#[tokio::test]
async fn min_rounds_blocks_then_lets_the_model_continue() {
    let harness = harness(vec![
        tool_reply("call_1", "complete_stage", &valid_args()),
        reply("我们继续聊聊你的项目吧。"),
    ]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(2, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "直接给我结论", &ctx, CancellationToken::new())
        .await
        .unwrap();

    // stage_not_ready 引导模型继续对话，回合正常结束。
    assert_eq!(result.reason, TurnEndReason::Done);
    assert_eq!(result.output, "我们继续聊聊你的项目吧。");
    assert!(result.stage_completion.is_none());

    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(session.current_stage, initial());
    assert!(
        !session
            .events
            .iter()
            .any(|event| matches!(event.kind, SessionEventKind::StageCompleted { .. }))
    );
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult {
            status: ToolStatus::Error,
            output,
            ..
        } if output.contains("stage_not_ready")
    )));

    let requests = harness.llm.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].tool_choice, ToolChoice::Auto);
    assert_eq!(requests[0].temperature, None);
}

#[tokio::test]
async fn invalid_output_consumes_one_repair_then_succeeds() {
    let harness = harness(vec![
        tool_reply("call_1", "complete_stage", &invalid_args()),
        tool_reply("call_2", "complete_stage", &valid_args()),
    ]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.stage_completion.is_some());
    assert_eq!(result.steps, 2);

    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(session.current_stage, initial());
    assert!(session.stage_completed);
    let pending = session
        .pending_transition
        .as_ref()
        .expect("passed non-final stage should enter pending decision");
    assert_eq!(pending.next_stage_position, position_for_test("offer"));
    assert_eq!(pending.next_stage_kind, StageKind::Offer);
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult {
            tool_call_id,
            status: ToolStatus::Error,
            output,
            ..
        } if tool_call_id == "call_1" && output.contains("invalid_evaluation")
    )));
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult {
            tool_call_id,
            status: ToolStatus::Ok,
            ..
        } if tool_call_id == "call_2"
    )));
}

#[tokio::test]
async fn second_invalid_output_ends_turn_without_stage_completed() {
    let harness = harness(vec![
        tool_reply("call_1", "complete_stage", &invalid_args()),
        tool_reply("call_2", "complete_stage", &invalid_args()),
    ]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.reason, TurnEndReason::Error);
    assert_eq!(result.error.as_deref(), Some("evaluation_failed"));
    assert_eq!(result.steps, 2);
    assert!(result.stage_completion.is_none());

    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(session.current_stage, initial());
    let error_calls = session
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            SessionEventKind::ToolResult {
                tool_call_id,
                status: ToolStatus::Error,
                ..
            } => Some(tool_call_id.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(error_calls, vec!["call_1".to_owned(), "call_2".to_owned()]);
    assert!(
        !session
            .events
            .iter()
            .any(|event| matches!(event.kind, SessionEventKind::StageCompleted { .. }))
    );
    assert!(matches!(
        &session.events.last().unwrap().kind,
        SessionEventKind::TurnEnded {
            turn_id: TurnId(1),
            reason: TurnEndReason::Error,
            steps: 2,
            error: Some(message),
        } if message == "evaluation_failed"
    ));
}

#[tokio::test]
async fn mixed_control_and_business_calls_are_rejected_without_executing() {
    let mut tools = ToolRegistry::new();
    tools
        .register(Arc::new(FakeTool::new("search", "搜索结果")))
        .unwrap();
    let mixed = ChatResponse {
        content: String::new(),
        tool_calls: vec![
            ToolCall {
                call_id: "call_stage".to_owned(),
                name: "complete_stage".to_owned(),
                arguments: valid_args(),
            },
            ToolCall {
                call_id: "call_search".to_owned(),
                name: "search".to_owned(),
                arguments: "{}".to_owned(),
            },
        ],
        usage: None,
    };
    let harness = harness_with(
        vec![
            mixed,
            tool_reply("call_fix", "complete_stage", &valid_args()),
        ],
        tools,
        8,
    );
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "查一下顺便提交", &ctx, CancellationToken::new())
        .await
        .unwrap();

    // 修复后仍可完成阶段。
    assert!(result.stage_completion.is_some());

    let session = harness.sessions.load(session.id).await.unwrap();
    // 整条响应被拒绝：两个调用都得到错误结果。
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult {
            tool_call_id,
            status: ToolStatus::Error,
            output,
            ..
        } if tool_call_id == "call_stage" && output.contains("control_action_must_be_alone")
    )));
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult {
            tool_call_id,
            status: ToolStatus::Error,
            output,
            ..
        } if tool_call_id == "call_search" && output.contains("control_action_must_be_alone")
    )));
    // 业务工具从未执行。
    assert!(!session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult { output, .. } if output == "搜索结果"
    )));
}

#[tokio::test]
async fn max_rounds_forces_evaluation_turn() {
    let harness = harness(vec![
        reply("第一轮对话。"),
        tool_reply("call_eval", "complete_stage", &valid_args()),
    ]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 1), "tech_0");

    let first = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(first.reason, TurnEndReason::Done);
    assert!(first.stage_completion.is_none());

    // 已有 1 条助手消息：下一请求达到 max_rounds，进入强制评估轮。
    let second = harness
        .agent
        .run_turn(session.id, "继续", &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert!(second.stage_completion.is_some());

    let requests = harness.llm.requests();
    assert_eq!(requests.len(), 2);
    // 对话轮：自动模式、无采样覆盖。
    assert_eq!(requests[0].tool_choice, ToolChoice::Auto);
    assert_eq!(requests[0].temperature, None);
    // 评估轮：只给控制动作、强制函数调用、低温度。
    assert_eq!(
        requests[1]
            .tools
            .iter()
            .map(|spec| spec.name.as_str())
            .collect::<Vec<_>>(),
        vec!["complete_stage"]
    );
    assert_eq!(
        requests[1].tool_choice,
        ToolChoice::Function {
            name: "complete_stage".to_owned()
        }
    );
    assert_eq!(requests[1].temperature, Some(0.2));
}

#[tokio::test]
async fn offer_stage_builds_terms_from_policy() {
    let harness = harness(vec![tool_reply(
        "call_offer",
        "complete_stage",
        &valid_offer_args(),
    )]);
    let session = harness
        .sessions
        .create(binding(), offer_initial())
        .await
        .unwrap();
    let ctx = turn_ctx(pipeline(1, 2), "offer");

    let result = harness
        .agent
        .run_turn(session.id, "期望月薪 20k", &ctx, CancellationToken::new())
        .await
        .unwrap();

    let completion = result.stage_completion.expect("offer should complete");
    let StageOutcome::OfferPending { offer } = completion.outcome else {
        panic!("expected OfferPending, got {:?}", completion.outcome);
    };
    assert_eq!(offer.base_salary, 20_000);
    assert_eq!(offer.months, 12);
    assert_eq!(offer.city, "杭州");
    assert_eq!(offer.bonus, "年终两个月");
    // 截止日期 = 签发日 + 策略天数；city 与 deadline 均由服务端生成。
    assert_eq!(
        (offer.deadline - offer.issued_at.date_naive()).num_days(),
        7
    );

    // OfferPending 不推进阶段。
    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(session.current_stage, offer_initial());
    assert!(matches!(
        &session.events.last().unwrap().kind,
        SessionEventKind::StageCompleted {
            stage_position,
            outcome: StageOutcome::OfferPending { .. },
            ..
        } if *stage_position == 1
    ));
}

#[tokio::test]
async fn offer_stage_without_terms_is_repaired() {
    let harness = harness(vec![
        tool_reply("call_1", "complete_stage", &valid_args()),
        tool_reply("call_2", "complete_stage", &valid_offer_args()),
    ]);
    let session = harness
        .sessions
        .create(binding(), offer_initial())
        .await
        .unwrap();
    let ctx = turn_ctx(pipeline(1, 2), "offer");

    let result = harness
        .agent
        .run_turn(session.id, "可以谈薪资了", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert!(result.stage_completion.is_some());

    let session = harness.sessions.load(session.id).await.unwrap();
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult {
            tool_call_id,
            status: ToolStatus::Error,
            output,
            ..
        } if tool_call_id == "call_1" && output.contains("invalid_arguments")
    )));
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::ToolResult {
            tool_call_id,
            status: ToolStatus::Ok,
            ..
        } if tool_call_id == "call_2"
    )));
}

#[tokio::test]
async fn cancellation_before_start_is_interrupted() {
    let harness = harness(Vec::new());
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = harness
        .agent
        .run_turn(session.id, "不会发送", &ctx, cancel)
        .await
        .unwrap();

    assert_eq!(result.reason, TurnEndReason::Interrupted);
    assert_eq!(result.steps, 0);
    assert!(result.stage_completion.is_none());
    assert!(harness.llm.requests().is_empty());

    let session = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(session.events.len(), 3);
    assert!(matches!(
        &session.events[1].kind,
        SessionEventKind::TurnStarted { turn_id: TurnId(1) }
    ));
    assert!(matches!(
        &session.events[2].kind,
        SessionEventKind::TurnEnded {
            turn_id: TurnId(1),
            reason: TurnEndReason::Interrupted,
            steps: 0,
            error: None,
        }
    ));
}

#[tokio::test]
async fn max_steps_is_a_normal_result() {
    let mut tools = ToolRegistry::new();
    tools
        .register(Arc::new(FakeTool::new("lookup", "42")))
        .unwrap();
    let harness = harness_with(vec![tool_reply("call_1", "lookup", "{}")], tools, 1);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "查", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.reason, TurnEndReason::MaxSteps);
    assert_eq!(result.steps, 1);
    assert_eq!(harness.llm.requests().len(), 1);

    let session = harness.sessions.load(session.id).await.unwrap();
    assert!(matches!(
        &session.events.last().unwrap().kind,
        SessionEventKind::TurnEnded {
            reason: TurnEndReason::MaxSteps,
            steps: 1,
            ..
        }
    ));
}

#[tokio::test]
async fn dangling_turn_is_repaired_on_next_turn() {
    let harness = harness(vec![reply("好的，我们继续。")]);
    let mut session = harness.sessions.create(binding(), initial()).await.unwrap();
    harness
        .sessions
        .append(
            &mut session,
            &[SessionEventKind::TurnStarted { turn_id: TurnId(1) }],
        )
        .await
        .unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = harness
        .agent
        .run_turn(session.id, "继续", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.turn_id, TurnId(2));

    let session = harness.sessions.load(session.id).await.unwrap();
    assert!(session.events.iter().any(|event| matches!(
        &event.kind,
        SessionEventKind::TurnEnded {
            turn_id: TurnId(1),
            reason: TurnEndReason::Interrupted,
            steps: 0,
            error: None,
        }
    )));
    assert_eq!(session.last_turn_id, TurnId(2));
    assert!(session.dangling_turn().is_none());
}

#[tokio::test]
async fn busy_session_rejects_second_turn() {
    let llm = Arc::new(MockLlmClient::wait_for_cancel());
    let sessions = Arc::new(StoreSessionService::new(
        Arc::new(MemorySessionStore::new()),
    ));
    let agent = Arc::new(AgentLoop::new(
        llm.clone(),
        Arc::new(DefaultContextBuilder),
        Arc::new(ToolRegistry::new()),
        sessions.clone(),
        LoopConfig { max_steps: 8 },
    ));
    let session = sessions.create(binding(), initial()).await.unwrap();
    let ctx = Arc::new(turn_ctx(pipeline(1, 4), "tech_0"));
    let cancel = CancellationToken::new();

    let handle = tokio::spawn({
        let agent = agent.clone();
        let ctx = ctx.clone();
        let cancel = cancel.clone();
        let id = session.id;
        async move { agent.run_turn(id, "占住会话", &ctx, cancel).await }
    });

    // 第一次模型调用已经在进行中，会话锁由这个真实回合持有。
    wait_for_requests(&llm, 1).await;
    assert!(matches!(
        agent
            .run_turn(session.id, "并发", &ctx, CancellationToken::new())
            .await,
        Err(LoopError::SessionBusy)
    ));

    cancel.cancel();
    let result = handle.await.unwrap().unwrap();
    assert_eq!(result.reason, TurnEndReason::Interrupted);
    assert_eq!(result.steps, 0);
}

#[tokio::test]
async fn model_error_keeps_partial_events() {
    let llm = Arc::new(MockLlmClient::from_results(vec![Err(
        crate::llm::LlmError::api("boom"),
    )]));
    let sessions = Arc::new(StoreSessionService::new(
        Arc::new(MemorySessionStore::new()),
    ));
    let agent = AgentLoop::new(
        llm,
        Arc::new(DefaultContextBuilder),
        Arc::new(ToolRegistry::new()),
        sessions.clone(),
        LoopConfig { max_steps: 8 },
    );
    let session = sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 4), "tech_0");

    let result = agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await
        .unwrap();

    assert_eq!(result.reason, TurnEndReason::Error);
    assert_eq!(result.steps, 0);
    assert!(result.error.as_deref().unwrap().contains("boom"));
    assert!(result.stage_completion.is_none());

    let session = sessions.load(session.id).await.unwrap();
    assert!(matches!(
        &session.events[1].kind,
        SessionEventKind::TurnStarted { .. }
    ));
    assert!(matches!(
        &session.events[2].kind,
        SessionEventKind::UserMessage { .. }
    ));
    assert!(matches!(
        &session.events[3].kind,
        SessionEventKind::TurnEnded {
            reason: TurnEndReason::Error,
            steps: 0,
            ..
        }
    ));
}

#[tokio::test]
async fn opening_turn_generates_first_question_once_and_is_idempotent() {
    let harness = harness(vec![reply("你好，请先简单介绍一下你自己和求职意向。")]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 2), "tech_0");

    let first = harness
        .agent
        .run_opening_turn(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap()
        .expect("first opening should run");
    assert_eq!(first.reason, TurnEndReason::Done);
    assert_eq!(first.output, "你好，请先简单介绍一下你自己和求职意向。");

    let second = harness
        .agent
        .run_opening_turn(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert!(second.is_none());

    let requests = harness.llm.requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].tools.is_empty());

    let loaded = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(crate::agent::session::user_round_in_stage(&loaded), 0);
    assert_eq!(crate::agent::session::assistant_count_in_stage(&loaded), 1);
}

#[tokio::test]
async fn empty_opening_response_does_not_consume_dialogue_round() {
    let harness = harness(vec![reply("   "), reply("请介绍一个你主导的项目。")]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 2), "tech_0");

    let failed = harness
        .agent
        .run_opening_turn(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap()
        .expect("empty opening should return error turn");
    assert_eq!(failed.reason, TurnEndReason::Error);

    let retried = harness
        .agent
        .run_opening_turn(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap()
        .expect("retry opening should succeed");
    assert_eq!(retried.reason, TurnEndReason::Done);

    let loaded = harness.sessions.load(session.id).await.unwrap();
    assert_eq!(crate::agent::session::assistant_count_in_stage(&loaded), 1);
}

#[tokio::test]
async fn evaluation_mode_repairs_plain_text_then_completes_stage() {
    let harness = harness(vec![
        reply("第一问：请介绍你的项目。"),
        reply("好的，我再追问一句……"),
        tool_reply("call_eval", "complete_stage", &valid_args()),
    ]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let ctx = turn_ctx(pipeline(1, 1), "tech_0");

    harness
        .agent
        .run_opening_turn(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap();

    // max_rounds = 1 且已有 1 条开场提问：本轮必须进入强制评估轮；模型首次误回纯文本后修复成功。
    let result = harness
        .agent
        .run_turn(
            session.id,
            "我负责过 Rust 后端服务开发。",
            &ctx,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.reason, TurnEndReason::Done);
    assert_eq!(result.steps, 2);
    assert!(result.stage_completion.is_some());
}

#[tokio::test]
async fn completed_stage_rejects_new_turn_until_accepted() {
    let harness = harness(vec![
        tool_reply("call_eval", "complete_stage", &valid_args()),
        reply("欢迎进入 Offer 沟通，请问你的期望薪资是？"),
    ]);
    let session = harness.sessions.create(binding(), initial()).await.unwrap();
    let pipe = pipeline(1, 4);
    let tech_ctx = turn_ctx(pipe.clone(), "tech_0");

    harness
        .agent
        .run_turn(session.id, "你好", &tech_ctx, CancellationToken::new())
        .await
        .unwrap();

    let blocked = harness
        .agent
        .run_turn(session.id, "继续聊", &tech_ctx, CancellationToken::new())
        .await;
    assert!(matches!(blocked, Err(LoopError::StageAlreadyCompleted)));

    harness
        .agent
        .decide_stage_transition(
            session.id,
            crate::agent::StageTransitionDecision::Accepted {
                next_stage_position: position_for_test("offer"),
                next_stage_kind: StageKind::Offer,
            },
        )
        .await
        .unwrap();

    let offer_ctx = turn_ctx(pipe, "offer");
    let next = harness
        .agent
        .run_turn(session.id, "期望 20k", &offer_ctx, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(next.reason, TurnEndReason::Done);
    assert_eq!(next.output, "欢迎进入 Offer 沟通，请问你的期望薪资是？");
}

#[tokio::test]
async fn resume_screen_rejects_dialogue_and_opening_turns() {
    let harness = harness(vec![reply("不应被调用")]);
    let session = harness
        .sessions
        .create(binding(), screening_initial())
        .await
        .unwrap();
    let ctx = turn_ctx(screening_pipeline(), "hr_screen");

    let turn_err = harness
        .agent
        .run_turn(session.id, "你好", &ctx, CancellationToken::new())
        .await;
    assert!(matches!(
        turn_err,
        Err(LoopError::UnsupportedStageOperation {
            stage_kind: "hr_screen",
            operation: "run_turn"
        })
    ));

    let opening_err = harness
        .agent
        .run_opening_turn(session.id, &ctx, CancellationToken::new())
        .await;
    assert!(matches!(
        opening_err,
        Err(LoopError::UnsupportedStageOperation {
            stage_kind: "hr_screen",
            operation: "run_opening_turn"
        })
    ));

    // 对话阶段调用 run_stage_evaluation 同样被拒绝。
    let dialogue_session = harness.sessions.create(binding(), initial()).await.unwrap();
    let dialogue_ctx = turn_ctx(pipeline(1, 2), "tech_0");
    let eval_err = harness
        .agent
        .run_stage_evaluation(dialogue_session.id, &dialogue_ctx, CancellationToken::new())
        .await;
    assert!(matches!(
        eval_err,
        Err(LoopError::UnsupportedStageOperation {
            stage_kind: "tech_interview",
            operation: "run_stage_evaluation"
        })
    ));
    assert!(harness.llm.requests().is_empty());
}

#[tokio::test]
async fn resume_screen_evaluation_completes_without_user_turns_and_is_idempotent() {
    let harness = harness(vec![
        // 第 1 次真实调用（取消后）：连续两次非法输出 -> evaluation_failed，不封存阶段
        tool_reply("call_bad_1", "complete_stage", &invalid_args()),
        tool_reply("call_bad_2", "complete_stage", &invalid_args()),
        // 第 2 次重试：正常返回评估结果并封存阶段
        tool_reply("call_screen", "complete_stage", &valid_args()),
    ]);
    let session = harness
        .sessions
        .create(binding(), screening_initial())
        .await
        .unwrap();
    let ctx = turn_ctx(screening_pipeline(), "hr_screen");

    // 1. 预先取消的令牌写入 Interrupted，不请求模型、不封存阶段。
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let interrupted = harness
        .agent
        .run_stage_evaluation(session.id, &ctx, cancelled)
        .await
        .unwrap()
        .expect("cancelled turn should record interrupted result");
    assert_eq!(interrupted.reason, TurnEndReason::Interrupted);
    assert!(interrupted.stage_completion.is_none());
    assert!(harness.llm.requests().is_empty());

    // 2. 评估修复耗尽后以 Error("evaluation_failed") 结束，不写入 StageCompleted，允许重试。
    let failed = harness
        .agent
        .run_stage_evaluation(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap()
        .expect("failed screening evaluation should return error result");
    assert_eq!(failed.reason, TurnEndReason::Error);
    assert_eq!(failed.error.as_deref(), Some("evaluation_failed"));
    assert!(failed.stage_completion.is_none());
    let after_fail = harness.sessions.load(session.id).await.unwrap();
    assert!(!after_fail.stage_completed);

    // 3. 重试成功：单回合完成评估并进入待决定态。
    let evaluated = harness
        .agent
        .run_stage_evaluation(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap()
        .expect("retried resume screening evaluation should succeed");
    assert_eq!(evaluated.reason, TurnEndReason::Done);
    let completion = evaluated.stage_completion.expect("stage should complete");
    assert_eq!(completion.record.stage_kind, StageKind::HrScreen);
    assert_eq!(completion.record.evaluation.total.value(), 75);
    assert!(completion.record.evaluation.passed);

    // 4. 已完成初筛再次触发保持幂等，不重复请求模型。
    let repeat = harness
        .agent
        .run_stage_evaluation(session.id, &ctx, CancellationToken::new())
        .await
        .unwrap();
    assert!(repeat.is_none());

    let requests = harness.llm.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[2].tool_choice,
        ToolChoice::Function {
            name: "complete_stage".to_owned()
        }
    );
    assert_eq!(requests[2].temperature, Some(0.2));
    // 前序失败回合的工具调用消息不应泄漏进重试评估回合的上下文。
    assert_eq!(requests[2].messages.len(), 2);

    let loaded = harness.sessions.load(session.id).await.unwrap();
    assert!(loaded.stage_completed);
    assert!(loaded.pending_transition.is_some());
    assert_eq!(crate::agent::session::user_round_in_stage(&loaded), 0);
}
