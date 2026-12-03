//! PostgreSQL 集成测试；未设置 `DATABASE_URL` 时跳过。

mod support;

use std::sync::Arc;

fn position_for_test(name: &str) -> u16 {
    match name {
        "hr" | "hr_screen" => 0,
        "exam" | "tech_1" => 1,
        "tech_2" | "offer_1" => 2,
        "offer" => 2,
        "tech_round_1" => 1,
        "ghost" | "missing" => 99,
        _ => 0,
    }
}

use careersim::{
    agent::session::{
        ApplicationId, SessionBinding, SessionError, SessionEventKind, SessionService, StageRef,
        StoreSessionService, TurnEndReason, TurnId, UserMessageSource,
    },
    pipeline::{
        model::{StageKind, StageOutcome},
        rubric::{Score, StageEvaluation},
    },
    postgres_session_service,
};
use sqlx::postgres::PgPoolOptions;
use support::CleanupGuard;

fn binding() -> SessionBinding {
    SessionBinding::ApplicationStage {
        application_id: ApplicationId::from_uuid(uuid::Uuid::new_v4()),
    }
}

fn stage_ref(key: &str, kind: StageKind) -> StageRef {
    StageRef {
        position: position_for_test(key),
        kind,
    }
}

fn evaluation() -> StageEvaluation {
    StageEvaluation {
        dimensions: Vec::new(),
        total: Score::new(75).unwrap(),
        passed: true,
        summary: "总评".to_owned(),
    }
}

async fn service() -> Option<(StoreSessionService, CleanupGuard)> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return None;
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
    let cleanup = CleanupGuard::new(&url);
    Some((postgres_session_service(pool), cleanup))
}

#[tokio::test]
async fn create_load_list_delete_roundtrip() {
    let Some((sessions, mut cleanup)) = service().await else {
        return;
    };
    let expected_binding = binding();
    let session = sessions
        .create(expected_binding, stage_ref("exam", StageKind::Exam))
        .await
        .unwrap();
    cleanup.track_session(session.id);

    let loaded = sessions.load(session.id).await.unwrap();
    assert_eq!(loaded.id, session.id);
    assert_eq!(loaded.current_stage, stage_ref("exam", StageKind::Exam));
    assert_eq!(loaded.events.len(), 1);
    assert_eq!(loaded.events[0].seq, 0);
    assert!(matches!(
        &loaded.events[0].kind,
        SessionEventKind::SessionMeta { session_id, binding: event_binding, initial_stage }
            if *session_id == session.id
                && *event_binding == expected_binding
                && *initial_stage == stage_ref("exam", StageKind::Exam)
    ));
    assert_eq!(loaded.last_seq, 0);
    assert_eq!(loaded.last_turn_id, TurnId(0));

    let summaries = sessions.list(100).await.unwrap();
    assert!(summaries.iter().any(|summary| summary.id == session.id));

    sessions.delete(session.id).await.unwrap();
    assert!(matches!(
        sessions.load(session.id).await,
        Err(SessionError::NotFound)
    ));
}

#[tokio::test]
async fn append_allocates_seq_and_advances_stage() {
    let Some((sessions, mut cleanup)) = service().await else {
        return;
    };
    let mut session = sessions
        .create(binding(), stage_ref("hr_screen", StageKind::HrScreen))
        .await
        .unwrap();
    cleanup.track_session(session.id);

    sessions
        .append(
            &mut session,
            &[
                SessionEventKind::TurnStarted { turn_id: TurnId(1) },
                SessionEventKind::UserMessage {
                    turn_id: TurnId(1),
                    content: "你好".to_owned(),
                    source: UserMessageSource::User,
                },
                SessionEventKind::AssistantMessage {
                    turn_id: TurnId(1),
                    content: "欢迎".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                SessionEventKind::TurnEnded {
                    turn_id: TurnId(1),
                    reason: TurnEndReason::Done,
                    steps: 1,
                    error: None,
                },
            ],
        )
        .await
        .unwrap();

    assert_eq!(
        session
            .events
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4]
    );

    let mut stale = session.clone();
    sessions
        .append(
            &mut session,
            &[
                SessionEventKind::TurnStarted { turn_id: TurnId(2) },
                SessionEventKind::TurnEnded {
                    turn_id: TurnId(2),
                    reason: TurnEndReason::Done,
                    steps: 0,
                    error: None,
                },
                SessionEventKind::StageCompleted {
                    turn_id: TurnId(2),
                    stage_position: position_for_test("hr_screen"),
                    stage_kind: StageKind::HrScreen,
                    evaluation: evaluation(),
                    outcome: StageOutcome::Advance {
                        next_stage_position: position_for_test("exam"),
                        next_stage_kind: StageKind::Exam,
                    },
                },
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        session.events[5..]
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![5, 6, 7]
    );

    let loaded = sessions.load(session.id).await.unwrap();
    assert_eq!(
        loaded.current_stage,
        stage_ref("hr_screen", StageKind::HrScreen)
    );
    assert!(loaded.stage_completed);
    let pending = loaded
        .pending_transition
        .as_ref()
        .expect("advance outcome should wait for candidate decision");
    assert_eq!(pending.next_stage_position, position_for_test("exam"));
    assert_eq!(pending.next_stage_kind, StageKind::Exam);
    assert_eq!(loaded.last_seq, 7);
    assert_eq!(loaded.last_turn_id, TurnId(2));
    assert_eq!(loaded.events.len(), 8);

    // 旧投影尝试结束旧阶段，由 CAS 拒绝。
    let conflict = sessions
        .append(
            &mut stale,
            &[SessionEventKind::StageCompleted {
                turn_id: TurnId(3),
                stage_position: position_for_test("hr_screen"),
                stage_kind: StageKind::HrScreen,
                evaluation: evaluation(),
                outcome: StageOutcome::Advance {
                    next_stage_position: position_for_test("exam"),
                    next_stage_kind: StageKind::Exam,
                },
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(conflict, SessionError::Conflict));

    sessions
        .decide_stage_transition(
            &mut session,
            careersim::agent::StageTransitionDecision::Accepted {
                next_stage_position: position_for_test("exam"),
                next_stage_kind: StageKind::Exam,
            },
        )
        .await
        .unwrap();

    let loaded = sessions.load(session.id).await.unwrap();
    assert_eq!(loaded.current_stage, stage_ref("exam", StageKind::Exam));
    assert!(!loaded.stage_completed);
    assert!(loaded.pending_transition.is_none());
    assert_eq!(loaded.last_seq, 8);

    sessions.delete(session.id).await.unwrap();
}

#[tokio::test]
async fn append_rejects_invalid_batches() {
    let Some((sessions, mut cleanup)) = service().await else {
        return;
    };
    let mut session = sessions
        .create(binding(), stage_ref("hr_screen", StageKind::HrScreen))
        .await
        .unwrap();
    cleanup.track_session(session.id);
    let id = session.id;

    let meta = sessions
        .append(
            &mut session,
            &[SessionEventKind::SessionMeta {
                session_id: id,
                binding: binding(),
                initial_stage: stage_ref("exam", StageKind::Exam),
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(meta, SessionError::InvalidEvent(_)));

    let not_last = sessions
        .append(
            &mut session,
            &[
                SessionEventKind::StageCompleted {
                    turn_id: TurnId(1),
                    stage_position: position_for_test("hr_screen"),
                    stage_kind: StageKind::HrScreen,
                    evaluation: evaluation(),
                    outcome: StageOutcome::Advance {
                        next_stage_position: position_for_test("exam"),
                        next_stage_kind: StageKind::Exam,
                    },
                },
                SessionEventKind::TurnStarted { turn_id: TurnId(1) },
            ],
        )
        .await
        .unwrap_err();
    assert!(matches!(not_last, SessionError::InvalidEvent(_)));

    // Advance 的下一阶段不得与当前阶段相同。
    let mut offer = sessions
        .create(binding(), stage_ref("offer", StageKind::Offer))
        .await
        .unwrap();
    cleanup.track_session(offer.id);
    let self_advance = sessions
        .append(
            &mut offer,
            &[SessionEventKind::StageCompleted {
                turn_id: TurnId(1),
                stage_position: position_for_test("offer"),
                stage_kind: StageKind::Offer,
                evaluation: evaluation(),
                outcome: StageOutcome::Advance {
                    next_stage_position: position_for_test("offer"),
                    next_stage_kind: StageKind::Offer,
                },
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(self_advance, SessionError::InvalidEvent(_)));

    sessions.delete(session.id).await.unwrap();
    sessions.delete(offer.id).await.unwrap();
}

#[tokio::test]
async fn concurrent_appends_receive_conflict_for_stale_writer() {
    let Some((sessions, mut cleanup)) = service().await else {
        return;
    };
    let sessions = Arc::new(sessions);
    let session = sessions
        .create(binding(), stage_ref("hr_screen", StageKind::HrScreen))
        .await
        .unwrap();
    cleanup.track_session(session.id);

    let mut first_session = sessions.load(session.id).await.unwrap();
    let mut second_session = sessions.load(session.id).await.unwrap();

    let first = {
        let sessions = sessions.clone();
        tokio::spawn(async move {
            sessions
                .append(
                    &mut first_session,
                    &[SessionEventKind::TurnStarted { turn_id: TurnId(1) }],
                )
                .await
        })
    };
    let second = {
        let sessions = sessions.clone();
        tokio::spawn(async move {
            sessions
                .append(
                    &mut second_session,
                    &[SessionEventKind::TurnStarted { turn_id: TurnId(2) }],
                )
                .await
        })
    };

    let first = first.await.unwrap();
    let second = second.await.unwrap();
    assert!(matches!(
        (first.is_ok(), second.is_ok()),
        (true, false) | (false, true)
    ));

    let loaded = sessions.load(session.id).await.unwrap();
    assert_eq!(loaded.last_seq, 1);
    assert_eq!(loaded.events.len(), 2);

    sessions.delete(session.id).await.unwrap();
}
