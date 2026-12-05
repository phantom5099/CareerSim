//! 投递与面试阶段 HTTP 路由：列表、详情、创建、面试回合、评分展示与下一阶段接受/拒绝。

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use tower_http::limit::RequestBodyLimitLayer;
use uuid::Uuid;

use super::{
    auth::AuthContext,
    error::{ApiError, render_backend_chain},
    format_timestamp,
    router::AppState,
};
use crate::{
    agent::session::{ApplicationId, SessionBinding, SessionService},
    application::{
        ApplicationError, ApplicationStatus, ApplicationView, CreateApplicationInput,
        OfferResponseStatus, OfferView, PendingStageTransitionView,
    },
    catalog::model::JobId,
    interview::{InterviewError, InterviewView},
    pipeline::model::StageKind,
    resume::model::ResumeId,
};

const BODY_LIMIT_BYTES: usize = 64 * 1024;

#[cfg(test)]
mod tests;

/// 请求 Future 被取消（客户端断开连接）时自动取消底层模型与工具调用。
struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/applications",
            get(list_applications).post(create_application),
        )
        .route("/api/v1/applications/{applicationId}", get(get_application))
        .route(
            "/api/v1/applications/{applicationId}/current",
            get(get_current_application),
        )
        .route(
            "/api/v1/applications/{applicationId}/advance",
            post(advance_application),
        )
        .route(
            "/api/v1/applications/{applicationId}/decline",
            post(decline_application),
        )
        .route(
            "/api/v1/applications/{applicationId}/interview",
            get(get_interview),
        )
        .route(
            "/api/v1/applications/{applicationId}/interview/start",
            post(start_interview_stage),
        )
        .route(
            "/api/v1/applications/{applicationId}/interview/turns",
            post(submit_interview_turn),
        )
        .route("/api/v1/offers", get(list_offers))
        .route(
            "/api/v1/offers/{applicationId}/respond",
            post(respond_to_offer),
        )
        .layer(RequestBodyLimitLayer::new(BODY_LIMIT_BYTES))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ApplicationStageResponse {
    position: u16,
    kind: String,
    title: String,
    state: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingStageTransitionResponse {
    from_position: u16,
    from_kind: String,
    next_stage_position: u16,
    next_stage_kind: String,
    next_stage_title: String,
    score: u8,
    pass_score: u8,
    summary: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ApplicationResponse {
    id: String,
    company_id: String,
    job_id: String,
    job_title: String,
    resume_id: String,
    resume_title: String,
    applied_at: String,
    status: String,
    current_stage: String,
    current_stage_position: u32,
    stages: Vec<ApplicationStageResponse>,
    next_action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_transition: Option<PendingStageTransitionResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InterviewStageResponse {
    position: u16,
    kind: String,
    title: String,
    role: String,
    min_rounds: u8,
    max_rounds: u8,
    pass_score: u8,
    focus: Vec<String>,
    user_rounds: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InterviewMessageResponse {
    seq: u64,
    turn_id: u64,
    role: &'static str,
    content: String,
    at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DimensionEvaluationResponse {
    key: String,
    label: String,
    weight: u16,
    score: u8,
    note: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StageOfferSummaryResponse {
    base_salary: u32,
    months: u8,
    bonus: String,
    city: String,
    issued_at: String,
    deadline: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StageEvaluationResponse {
    total: u8,
    pass_score: u8,
    passed: bool,
    summary: String,
    dimensions: Vec<DimensionEvaluationResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offer: Option<StageOfferSummaryResponse>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InterviewResponse {
    application: ApplicationResponse,
    stage: InterviewStageResponse,
    messages: Vec<InterviewMessageResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    evaluation: Option<StageEvaluationResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_transition: Option<PendingStageTransitionResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<&'static str>,
    needs_opening: bool,
    is_review: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OfferResponse {
    id: String,
    company_id: String,
    job_id: String,
    job_title: String,
    resume_id: String,
    resume_title: String,
    base_salary: u32,
    months: u8,
    bonus: String,
    city: String,
    issued_at: String,
    deadline: String,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OfferResponseRequest {
    status: OfferResponseStatus,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateApplicationRequest {
    job_id: Uuid,
    resume_id: Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InterviewQuery {
    position: Option<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubmitTurnRequest {
    content: String,
}

impl From<ApplicationError> for ApiError {
    fn from(error: ApplicationError) -> Self {
        match error {
            ApplicationError::JobUnavailable
            | ApplicationError::ResumeNotFound
            | ApplicationError::SessionNotFound
            | ApplicationError::NotFound => ApiError::not_found("application resource not found"),
            ApplicationError::Conflict => ApiError::conflict("application already exists"),
            ApplicationError::InvalidState(reason) => {
                ApiError::validation_fields(reason, vec!["application".to_owned()])
            }
            ApplicationError::Backend { message, source } => {
                tracing::error!(
                    error_kind = "backend",
                    error = %render_backend_chain(&message, source.as_deref()),
                    "application backend error"
                );
                ApiError::internal_error()
            }
        }
    }
}

impl From<InterviewError> for ApiError {
    fn from(error: InterviewError) -> Self {
        match error {
            InterviewError::NotFound => ApiError::not_found("application resource not found"),
            InterviewError::SessionBusy => {
                ApiError::conflict("interview session is currently processing another request")
            }
            InterviewError::InvalidInput(reason) => {
                ApiError::validation_fields(reason, vec!["content".to_owned()])
            }
            InterviewError::InvalidState(reason) => {
                ApiError::validation_fields(reason, vec!["application".to_owned()])
            }
            InterviewError::Cancelled => {
                ApiError::conflict("interview request was cancelled before completion")
            }
            InterviewError::TurnFailed(reason) => {
                tracing::warn!(error_kind = "llm_turn", error = %reason, "interview turn failed");
                ApiError::upstream_error("model response or evaluation failed")
            }
            InterviewError::Backend { message, source } => {
                tracing::error!(
                    error_kind = "backend",
                    error = %render_backend_chain(&message, source.as_deref()),
                    "interview backend error"
                );
                ApiError::internal_error()
            }
        }
    }
}

fn session_error(error: crate::agent::session::SessionError) -> ApiError {
    tracing::error!(error_kind = "session", error = %error, "application session error");
    ApiError::internal_error()
}

fn stage_state(status: ApplicationStatus, position: u16, current: u32) -> &'static str {
    if status == ApplicationStatus::Rejected && u32::from(position) == current {
        "failed"
    } else if u32::from(position) < current
        || (matches!(
            status,
            ApplicationStatus::Withdrawn | ApplicationStatus::Offer
        ) && u32::from(position) == current)
    {
        "done"
    } else if u32::from(position) == current {
        "current"
    } else {
        "pending"
    }
}

fn next_action(
    kind: StageKind,
    title: &str,
    status: ApplicationStatus,
    pending_transition: Option<&PendingStageTransitionView>,
) -> String {
    match status {
        ApplicationStatus::Offer => "Offer 已发出 · 请在截止日前答复".to_owned(),
        ApplicationStatus::Rejected => "流程结束 · 可查看面试复盘".to_owned(),
        ApplicationStatus::Withdrawn => "已拒绝下一流程 · 投递已结束".to_owned(),
        ApplicationStatus::Active => {
            if let Some(pending) = pending_transition {
                return format!(
                    "已通过本轮评估（{} 分）· 请选择接受或拒绝进入{}",
                    pending.score, pending.next_stage_title
                );
            }
            match kind {
                StageKind::HrScreen => "待简历初筛 · 点击开始模型评估".to_owned(),
                StageKind::Exam => "进入在线笔试 · 等待开始作答".to_owned(),
                StageKind::Offer => "进入 Offer 沟通 · 等待协商条件".to_owned(),
                _ => format!("进入{title} · 等待开始面试"),
            }
        }
    }
}

fn to_pending_transition_response(
    pending: PendingStageTransitionView,
) -> PendingStageTransitionResponse {
    PendingStageTransitionResponse {
        from_position: pending.from_position,
        from_kind: pending.from_kind.as_str().to_owned(),
        next_stage_position: pending.next_stage_position,
        next_stage_kind: pending.next_stage_kind.as_str().to_owned(),
        next_stage_title: pending.next_stage_title,
        score: pending.score,
        pass_score: pending.pass_score,
        summary: pending.summary,
    }
}

fn to_response(view: ApplicationView) -> Result<ApplicationResponse, ApiError> {
    let current = view
        .stages
        .iter()
        .find(|stage| u32::from(stage.position) == view.application.stage_position)
        .ok_or_else(ApiError::internal_error)?;
    let stages = view
        .stages
        .iter()
        .map(|stage| ApplicationStageResponse {
            position: stage.position,
            kind: stage.kind.as_str().to_owned(),
            title: stage.title.clone(),
            state: stage_state(
                view.application.status,
                stage.position,
                view.application.stage_position,
            ),
        })
        .collect();
    let action = next_action(
        current.kind,
        &current.title,
        view.application.status,
        view.pending_transition.as_ref(),
    );
    Ok(ApplicationResponse {
        id: view.application.id.into_uuid().to_string(),
        company_id: view.company_id.into_uuid().to_string(),
        job_id: view.application.job_id.into_uuid().to_string(),
        job_title: view.job_title,
        resume_id: view.application.resume_id.into_uuid().to_string(),
        resume_title: view
            .resume_title
            .unwrap_or_else(|| "已删除的简历".to_owned()),
        applied_at: format_timestamp(view.application.created_at),
        status: view.application.status.as_str().to_owned(),
        current_stage: current.kind.as_str().to_owned(),
        current_stage_position: view.application.stage_position,
        stages,
        next_action: action,
        score: view.latest_score,
        pending_transition: view.pending_transition.map(to_pending_transition_response),
    })
}

fn to_interview_response(view: InterviewView) -> Result<InterviewResponse, ApiError> {
    Ok(InterviewResponse {
        application: to_response(view.application)?,
        stage: InterviewStageResponse {
            position: view.stage.position,
            kind: view.stage.kind.as_str().to_owned(),
            title: view.stage.title,
            role: view.stage.role.as_str().to_owned(),
            min_rounds: view.stage.min_rounds,
            max_rounds: view.stage.max_rounds,
            pass_score: view.stage.pass_score,
            focus: view.stage.focus,
            user_rounds: view.stage.user_rounds,
        },
        messages: view
            .messages
            .into_iter()
            .map(|msg| InterviewMessageResponse {
                seq: msg.seq,
                turn_id: msg.turn_id,
                role: msg.role.as_str(),
                content: msg.content,
                at: format_timestamp(msg.at),
            })
            .collect(),
        evaluation: view.evaluation.map(|eval| StageEvaluationResponse {
            total: eval.total,
            pass_score: eval.pass_score,
            passed: eval.passed,
            summary: eval.summary,
            dimensions: eval
                .dimensions
                .into_iter()
                .map(|dim| DimensionEvaluationResponse {
                    key: dim.key,
                    label: dim.label,
                    weight: dim.weight,
                    score: dim.score,
                    note: dim.note,
                })
                .collect(),
            offer: eval.offer.map(|offer| StageOfferSummaryResponse {
                base_salary: offer.base_salary,
                months: offer.months,
                bonus: offer.bonus,
                city: offer.city,
                issued_at: format_timestamp(offer.issued_at),
                deadline: offer.deadline.to_string(),
            }),
        }),
        pending_transition: view.pending_transition.map(to_pending_transition_response),
        decision: view.decision.map(|decision| decision.as_str()),
        needs_opening: view.needs_opening,
        is_review: view.is_review,
    })
}

fn to_offer_response(view: OfferView) -> OfferResponse {
    OfferResponse {
        id: view.application_id.into_uuid().to_string(),
        company_id: view.company_id.into_uuid().to_string(),
        job_id: view.job_id.into_uuid().to_string(),
        job_title: view.job_title,
        resume_id: view.resume_id.into_uuid().to_string(),
        resume_title: view
            .resume_title
            .unwrap_or_else(|| "已删除的简历".to_owned()),
        base_salary: view.offer.base_salary,
        months: view.offer.months,
        bonus: view.offer.bonus,
        city: view.offer.city,
        issued_at: format_timestamp(view.offer.issued_at),
        deadline: view.offer.deadline.to_string(),
        status: view.response_status.as_str().to_owned(),
    }
}

async fn list_applications(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<ApplicationResponse>>, ApiError> {
    let views = state.application.list_views(auth.user_id).await?;
    views
        .into_iter()
        .map(to_response)
        .collect::<Result<Vec<_>, _>>()
        .map(Json)
}

async fn list_offers(
    State(state): State<AppState>,
    auth: AuthContext,
) -> Result<Json<Vec<OfferResponse>>, ApiError> {
    let views = state.application.list_offer_views(auth.user_id).await?;
    Ok(Json(views.into_iter().map(to_offer_response).collect()))
}

async fn respond_to_offer(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
    Json(request): Json<OfferResponseRequest>,
) -> Result<Json<OfferResponse>, ApiError> {
    let view = state
        .application
        .update_offer_response(
            auth.user_id,
            ApplicationId::from_uuid(application_id),
            request.status,
            Utc::now(),
        )
        .await?;
    Ok(Json(to_offer_response(view)))
}

async fn get_application(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
) -> Result<Json<ApplicationResponse>, ApiError> {
    let view = state
        .application
        .get_view(auth.user_id, ApplicationId::from_uuid(application_id))
        .await?;
    Ok(Json(to_response(view)?))
}

async fn get_current_application(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
) -> Result<Json<ApplicationResponse>, ApiError> {
    get_application(State(state), auth, Path(application_id)).await
}

async fn create_application(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(request): Json<CreateApplicationRequest>,
) -> Result<(StatusCode, Json<ApplicationResponse>), ApiError> {
    let application_id = ApplicationId::generate();
    let stage = state
        .application
        .initial_stage(auth.user_id, JobId::from_uuid(request.job_id))
        .await?;
    let session = state
        .sessions
        .create(
            SessionBinding::ApplicationStage { application_id },
            stage.clone(),
        )
        .await
        .map_err(session_error)?;
    let created = state
        .application
        .create(
            auth.user_id,
            CreateApplicationInput {
                id: application_id,
                job_id: JobId::from_uuid(request.job_id),
                resume_id: ResumeId::from_uuid(request.resume_id),
                session_id: session.id,
            },
            stage,
            Utc::now(),
        )
        .await;
    if let Err(error) = created {
        let _ = state.sessions.delete(session.id).await;
        return Err(error.into());
    }
    let view = state
        .application
        .get_view(auth.user_id, application_id)
        .await?;
    Ok((StatusCode::CREATED, Json(to_response(view)?)))
}

async fn advance_application(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
) -> Result<Json<ApplicationResponse>, ApiError> {
    let updated = state
        .interview
        .decide_stage_transition(&auth.user, ApplicationId::from_uuid(application_id), true)
        .await?;
    Ok(Json(to_response(updated)?))
}

async fn decline_application(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
) -> Result<Json<ApplicationResponse>, ApiError> {
    let updated = state
        .interview
        .decide_stage_transition(&auth.user, ApplicationId::from_uuid(application_id), false)
        .await?;
    Ok(Json(to_response(updated)?))
}

async fn get_interview(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
    Query(query): Query<InterviewQuery>,
) -> Result<Json<InterviewResponse>, ApiError> {
    let view = state
        .interview
        .get_interview(
            &auth.user,
            ApplicationId::from_uuid(application_id),
            query.position,
        )
        .await?;
    Ok(Json(to_interview_response(view)?))
}

async fn start_interview_stage(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
) -> Result<Json<InterviewResponse>, ApiError> {
    let cancel = CancellationToken::new();
    let _guard = CancelOnDrop(cancel.clone());
    let view = state
        .interview
        .start_stage(&auth.user, ApplicationId::from_uuid(application_id), cancel)
        .await?;
    Ok(Json(to_interview_response(view)?))
}

async fn submit_interview_turn(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(application_id): Path<Uuid>,
    Json(request): Json<SubmitTurnRequest>,
) -> Result<Json<InterviewResponse>, ApiError> {
    let cancel = CancellationToken::new();
    let _guard = CancelOnDrop(cancel.clone());
    let view = state
        .interview
        .submit_turn(
            &auth.user,
            ApplicationId::from_uuid(application_id),
            request.content,
            cancel,
        )
        .await?;
    Ok(Json(to_interview_response(view)?))
}
