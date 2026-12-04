//! 投递与面试 PostgreSQL 集成测试；未设置 `DATABASE_URL` 时跳过。
//!
//! 覆盖：真实 PostgreSQL 上的 `get_context`、`LATERAL` 派生 `latest_score`/`pending_transition`、
//! 开场提问、模型评估通过后接受推进与拒绝撤回。

mod support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use careersim::{
    account::{
        model::User, password::Argon2idHasher, postgres_account_service, service::RegisterInput,
    },
    agent::{
        agent_loop::{AgentLoop, LoopConfig},
        context::DefaultContextBuilder,
        session::{ApplicationId, SessionBinding, SessionService},
        tool::{ToolCall, ToolRegistry},
    },
    application::{
        ApplicationError, ApplicationStatus, CreateApplicationInput, postgres_application_service,
    },
    catalog::model::JobId,
    interview::{InterviewError, InterviewService},
    llm::client::{ChatRequest, ChatResponse, LlmClient, LlmError},
    pipeline::model::StageKind,
    postgres_session_service,
    resume::{
        content::ResumeContent, postgres_resume_service, service::CreateResumeInput,
        storage::LocalFsAttachmentStore,
    },
};
use chrono::Utc;
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use support::CleanupGuard;
use tokio_util::sync::CancellationToken;

/// 种子岗位：星屿科技 2027 校招后端开发工程师（hr_screen -> exam -> tech_interview -> offer）。
const SEED_BACKEND_JOB_ID: &str = "d1000000-0000-4000-8000-000000000001";
/// 种子岗位：星屿科技 2027 校招产品经理（hr_screen -> manager_interview -> offer）。
const SEED_PM_JOB_ID: &str = "d1000000-0000-4000-8000-000000000003";

struct ScriptedLlm {
    responses: Mutex<std::collections::VecDeque<ChatResponse>>,
}

impl ScriptedLlm {
    fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
        }
    }
}

#[async_trait]
impl LlmClient for ScriptedLlm {
    async fn complete(
        &self,
        _request: ChatRequest,
        _cancel: &CancellationToken,
    ) -> Result<ChatResponse, LlmError> {
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| LlmError::api("no scripted response left"))
    }
}

fn hr_screen_pass(dimensions: serde_json::Value, summary: &str) -> ChatResponse {
    ChatResponse {
        content: String::new(),
        tool_calls: vec![ToolCall {
            call_id: "call_eval".to_owned(),
            name: "complete_stage".to_owned(),
            arguments: json!({
                "dimensions": dimensions,
                "summary": summary
            })
            .to_string(),
        }],
        usage: None,
    }
}

async fn setup_user(
    pool: &sqlx::PgPool,
    cleanup: &mut CleanupGuard,
    tag: &str,
) -> (User, careersim::resume::model::ResumeId) {
    let hasher = Arc::new(Argon2idHasher::new().expect("argon2 hasher"));
    let account = postgres_account_service(pool.clone(), hasher);
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let grant = account
        .register(RegisterInput {
            username: format!("iv{tag}{}", suffix % 1_000_000_000),
            password: "password123".to_owned(),
            display_name: "面试集成测试".to_owned(),
        })
        .await
        .expect("register user");
    cleanup.track_user(grant.user.id);

    let root = std::env::temp_dir().join(format!(
        "careersim-pg-interview-{tag}-{}",
        uuid::Uuid::new_v4()
    ));
    cleanup.track_directory(root.clone());
    let resumes =
        postgres_resume_service(pool.clone(), Arc::new(LocalFsAttachmentStore::new(&root)));
    let resume = resumes
        .create_online(
            grant.user.id,
            CreateResumeInput {
                title: "集成测试简历".to_owned(),
                content: ResumeContent {
                    name: "测试候选人".to_owned(),
                    summary: "熟悉 Rust、PostgreSQL 与分布式系统".to_owned(),
                    ..ResumeContent::default()
                },
            },
        )
        .await
        .expect("create resume");
    (grant.user, resume.id)
}

#[tokio::test]
async fn postgres_interview_accept_and_decline_roundtrip() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect(&url)
        .await
        .expect("connect to PostgreSQL");
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("run migrations");

    let mut cleanup = CleanupGuard::new(&url);
    let (user, resume_id) = setup_user(&pool, &mut cleanup, "flow").await;

    let root = std::env::temp_dir().join(format!("careersim-pg-iv-{}", uuid::Uuid::new_v4()));
    cleanup.track_directory(root.clone());

    let applications = Arc::new(postgres_application_service(pool.clone()));
    let resumes = Arc::new(postgres_resume_service(
        pool.clone(),
        Arc::new(LocalFsAttachmentStore::new(&root)),
    ));
    let sessions = Arc::new(postgres_session_service(pool.clone()));
    let llm = Arc::new(ScriptedLlm::new(vec![
        // 投递 1（后端）：点击开始初筛直接完成书面评估
        hr_screen_pass(
            json!([
                {"key": "match", "score": 85, "note": "技术栈匹配"},
                {"key": "clarity", "score": 75, "note": "表达清晰"}
            ]),
            "后端初筛通过。",
        ),
        // 投递 2（产品）：点击开始初筛直接完成书面评估
        hr_screen_pass(
            json!([
                {"key": "match", "score": 80, "note": "产品思路清晰"}
            ]),
            "产品初筛通过。",
        ),
    ]));
    let agent = Arc::new(AgentLoop::new(
        llm,
        Arc::new(DefaultContextBuilder),
        Arc::new(ToolRegistry::new()),
        sessions.clone(),
        LoopConfig { max_steps: 8 },
    ));
    let interview = InterviewService::new(applications.clone(), resumes, sessions.clone(), agent);

    // 1) 创建投递 1（后端）
    let job1 = JobId::from_uuid(SEED_BACKEND_JOB_ID.parse().unwrap());
    let app1_id = ApplicationId::generate();
    let stage1 = applications.initial_stage(user.id, job1).await.unwrap();
    let sess1 = sessions
        .create(
            SessionBinding::ApplicationStage {
                application_id: app1_id,
            },
            stage1.clone(),
        )
        .await
        .unwrap();
    cleanup.track_session(sess1.id);
    applications
        .create(
            user.id,
            CreateApplicationInput {
                id: app1_id,
                job_id: job1,
                resume_id,
                session_id: sess1.id,
            },
            stage1,
            Utc::now(),
        )
        .await
        .unwrap();

    // 简历初筛阶段初始不触发开场提问，轮次为 0，且拒绝候选人提交回答。
    let initial = interview.get_interview(&user, app1_id, None).await.unwrap();
    assert!(!initial.needs_opening);
    assert_eq!(initial.stage.min_rounds, 0);
    assert_eq!(initial.stage.max_rounds, 0);

    let turn_err = interview
        .submit_turn(
            &user,
            app1_id,
            "简历初筛不应接受候选人回答。".to_owned(),
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(turn_err, Err(InterviewError::InvalidState(_))));

    // 用户点击开始初筛评估 -> 单回合直接产出评分并进入待决定态。
    let evaluated = interview
        .start_stage(&user, app1_id, CancellationToken::new())
        .await
        .unwrap();
    assert!(!evaluated.needs_opening);
    assert!(evaluated.messages.is_empty());
    let eval = evaluated.evaluation.expect("stage evaluation should exist");
    assert!(eval.passed);
    assert_eq!(eval.total, 81); // 85*60% + 75*40% = 81
    let pending = evaluated
        .pending_transition
        .expect("passed hr_screen should await user decision");
    assert_eq!(pending.next_stage_position, 1);
    assert_eq!(pending.next_stage_kind, StageKind::Exam);

    // 通过真实 PostgreSQL LATERAL 查询确认 list_views / get_view 均正确返回待决转移与分数。
    let views = applications.list_views(user.id).await.unwrap();
    let app1_view = views.iter().find(|v| v.application.id == app1_id).unwrap();
    assert_eq!(app1_view.latest_score, Some(81));
    assert_eq!(
        app1_view
            .pending_transition
            .as_ref()
            .map(|p| p.next_stage_position),
        Some(1)
    );

    // 接受下一流程 -> 推进至 position 1 (exam)，pending_transition 清除，且下一阶段需要开场提问。
    let accepted = interview
        .decide_stage_transition(&user, app1_id, true)
        .await
        .unwrap();
    assert_eq!(accepted.application.status, ApplicationStatus::Active);
    assert_eq!(accepted.application.stage_position, 1);
    assert!(accepted.pending_transition.is_none());
    let exam_room = interview.get_interview(&user, app1_id, None).await.unwrap();
    assert!(exam_room.needs_opening);

    // 2) 创建投递 2（产品），初筛评估通过后选择拒绝下一流程 -> withdrawn
    let job2 = JobId::from_uuid(SEED_PM_JOB_ID.parse().unwrap());
    let app2_id = ApplicationId::generate();
    let stage2 = applications.initial_stage(user.id, job2).await.unwrap();
    let sess2 = sessions
        .create(
            SessionBinding::ApplicationStage {
                application_id: app2_id,
            },
            stage2.clone(),
        )
        .await
        .unwrap();
    cleanup.track_session(sess2.id);
    applications
        .create(
            user.id,
            CreateApplicationInput {
                id: app2_id,
                job_id: job2,
                resume_id,
                session_id: sess2.id,
            },
            stage2,
            Utc::now(),
        )
        .await
        .unwrap();

    interview
        .start_stage(&user, app2_id, CancellationToken::new())
        .await
        .unwrap();
    let declined = interview
        .decide_stage_transition(&user, app2_id, false)
        .await
        .unwrap();
    assert_eq!(declined.application.status, ApplicationStatus::Withdrawn);
    assert_eq!(declined.application.stage_position, 0);
    assert!(declined.pending_transition.is_none());

    // 3) 真实 PostgreSQL 部分唯一索引校验：进行中的 job1 禁止重复投递，已撤回结束的 job2 允许重新投递。
    let dup_app1_id = ApplicationId::generate();
    let dup_stage1 = applications.initial_stage(user.id, job1).await.unwrap();
    let dup_sess1 = sessions
        .create(
            SessionBinding::ApplicationStage {
                application_id: dup_app1_id,
            },
            dup_stage1.clone(),
        )
        .await
        .unwrap();
    cleanup.track_session(dup_sess1.id);
    let conflict = applications
        .create(
            user.id,
            CreateApplicationInput {
                id: dup_app1_id,
                job_id: job1,
                resume_id,
                session_id: dup_sess1.id,
            },
            dup_stage1,
            Utc::now(),
        )
        .await;
    assert!(matches!(conflict, Err(ApplicationError::Conflict)));

    let reapply_app2_id = ApplicationId::generate();
    let reapply_stage2 = applications.initial_stage(user.id, job2).await.unwrap();
    let reapply_sess2 = sessions
        .create(
            SessionBinding::ApplicationStage {
                application_id: reapply_app2_id,
            },
            reapply_stage2.clone(),
        )
        .await
        .unwrap();
    cleanup.track_session(reapply_sess2.id);
    let reapplied = applications
        .create(
            user.id,
            CreateApplicationInput {
                id: reapply_app2_id,
                job_id: job2,
                resume_id,
                session_id: reapply_sess2.id,
            },
            reapply_stage2,
            Utc::now(),
        )
        .await
        .unwrap();
    assert_eq!(reapplied.status, ApplicationStatus::Active);
    assert_ne!(reapplied.id, app2_id);
}
