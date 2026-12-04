//! 面试阶段编排服务：查询阶段视图、生成开场提问、提交对话/评估回合、处理下一阶段接受或拒绝。

use std::sync::Arc;

use chrono::Utc;
use tokio_util::sync::CancellationToken;
use tracing::{info, instrument, warn};

use super::{
    brief::{build_offer_policy, build_stage_brief, extract_prior_summaries},
    model::{
        DimensionEvaluationView, InterviewError, InterviewMessageRole, InterviewMessageView,
        InterviewStageView, InterviewView, StageDecisionKind, StageEvaluationView,
    },
};
use crate::{
    account::model::User,
    agent::{
        agent_loop::{AgentLoop, LoopError, TurnResult},
        context::TurnContext,
        session::{
            ApplicationId, Session, SessionError, SessionEventKind, SessionService,
            StageTransitionDecision, TurnEndReason, UserMessageSource, has_opening_in_stage,
        },
    },
    application::{
        ApplicationContext, ApplicationError, ApplicationService, ApplicationStatus,
        ApplicationView, PendingStageTransitionView,
    },
    pipeline::{
        model::{StageDefinition, StageOutcome, StagePosition},
        rubric::StageEvaluation,
    },
    resume::{model::ResumeError, service::ResumeService},
};

/// 候选人单条回答的字符数上限。
const MAX_TURN_INPUT_CHARS: usize = 4000;

pub struct InterviewService {
    applications: Arc<ApplicationService>,
    resumes: Arc<ResumeService>,
    sessions: Arc<dyn SessionService>,
    agent: Arc<AgentLoop>,
}

impl InterviewService {
    pub fn new(
        applications: Arc<ApplicationService>,
        resumes: Arc<ResumeService>,
        sessions: Arc<dyn SessionService>,
        agent: Arc<AgentLoop>,
    ) -> Self {
        Self {
            applications,
            resumes,
            sessions,
            agent,
        }
    }

    #[instrument(
        name = "interview.get",
        level = "debug",
        skip(self, user),
        fields(user_id = ?user.id, application_id = %application_id, position = ?requested_position)
    )]
    pub async fn get_interview(
        &self,
        user: &User,
        application_id: ApplicationId,
        requested_position: Option<StagePosition>,
    ) -> Result<InterviewView, InterviewError> {
        let mut app_ctx = self
            .applications
            .get_context(user.id, application_id)
            .await
            .map_err(map_application_error)?;
        let session = self
            .sessions
            .load(app_ctx.view.application.session_id)
            .await
            .map_err(map_session_error)?;
        self.reconcile_application(user, &mut app_ctx, &session)
            .await?;

        self.build_interview_view(&app_ctx, &session, requested_position)
    }

    #[instrument(
        name = "interview.start_stage",
        level = "debug",
        skip(self, user, cancel),
        fields(user_id = ?user.id, application_id = %application_id)
    )]
    pub async fn start_stage(
        &self,
        user: &User,
        application_id: ApplicationId,
        cancel: CancellationToken,
    ) -> Result<InterviewView, InterviewError> {
        let mut app_ctx = self
            .applications
            .get_context(user.id, application_id)
            .await
            .map_err(map_application_error)?;
        let session = self
            .sessions
            .load(app_ctx.view.application.session_id)
            .await
            .map_err(map_session_error)?;
        self.reconcile_application(user, &mut app_ctx, &session)
            .await?;

        if app_ctx.view.application.status != ApplicationStatus::Active || session.stage_completed {
            return self.build_interview_view(&app_ctx, &session, None);
        }

        let turn_ctx = self.build_turn_context(user, &app_ctx, &session).await?;
        if turn_ctx.stage.kind.requires_dialogue() {
            if has_opening_in_stage(&session) {
                return self.build_interview_view(&app_ctx, &session, None);
            }
            let outcome = self
                .agent
                .run_opening_turn(app_ctx.view.application.session_id, &turn_ctx, cancel)
                .await
                .map_err(map_loop_error)?;

            if let Some(result) = outcome {
                match result.reason {
                    TurnEndReason::Done => {}
                    TurnEndReason::Interrupted => return Err(InterviewError::Cancelled),
                    TurnEndReason::Error | TurnEndReason::MaxSteps => {
                        return Err(InterviewError::TurnFailed(result.error.unwrap_or_else(
                            || "failed to generate opening question".to_owned(),
                        )));
                    }
                }
            }
        } else {
            let current_position = u32::from(turn_ctx.stage.position);
            let outcome = self
                .agent
                .run_stage_evaluation(app_ctx.view.application.session_id, &turn_ctx, cancel)
                .await
                .map_err(map_loop_error)?;

            if let Some(result) = outcome {
                self.apply_turn_result(
                    user,
                    application_id,
                    current_position,
                    &result,
                    "resume screening evaluation did not complete",
                )
                .await?;
            }
            app_ctx.view = self
                .applications
                .get_view(user.id, application_id)
                .await
                .map_err(map_application_error)?;
        }

        let updated_session = self
            .sessions
            .load(app_ctx.view.application.session_id)
            .await
            .map_err(map_session_error)?;
        self.build_interview_view(&app_ctx, &updated_session, None)
    }

    #[instrument(
        name = "interview.submit_turn",
        level = "debug",
        skip(self, user, content, cancel),
        fields(user_id = ?user.id, application_id = %application_id)
    )]
    pub async fn submit_turn(
        &self,
        user: &User,
        application_id: ApplicationId,
        content: String,
        cancel: CancellationToken,
    ) -> Result<InterviewView, InterviewError> {
        let trimmed = content.trim();
        let chars = trimmed.chars().count();
        if chars == 0 || chars > MAX_TURN_INPUT_CHARS {
            return Err(InterviewError::InvalidInput(format!(
                "content must be 1..={MAX_TURN_INPUT_CHARS} characters"
            )));
        }

        let mut app_ctx = self
            .applications
            .get_context(user.id, application_id)
            .await
            .map_err(map_application_error)?;
        let session = self
            .sessions
            .load(app_ctx.view.application.session_id)
            .await
            .map_err(map_session_error)?;
        self.reconcile_application(user, &mut app_ctx, &session)
            .await?;

        if app_ctx.view.application.status != ApplicationStatus::Active {
            return Err(InterviewError::InvalidState(
                "application is no longer active".to_owned(),
            ));
        }
        if session.pending_transition.is_some() {
            return Err(InterviewError::InvalidState(
                "stage evaluation passed; accept or decline the next stage first".to_owned(),
            ));
        }
        if session.stage_completed {
            return Err(InterviewError::InvalidState(
                "current stage is already completed".to_owned(),
            ));
        }

        let turn_ctx = self.build_turn_context(user, &app_ctx, &session).await?;
        if !turn_ctx.stage.kind.requires_dialogue() {
            return Err(InterviewError::InvalidState(
                "resume screening stage does not accept candidate answers".to_owned(),
            ));
        }
        let current_position = u32::from(turn_ctx.stage.position);
        let result = self
            .agent
            .run_turn(
                app_ctx.view.application.session_id,
                trimmed.to_owned(),
                &turn_ctx,
                cancel,
            )
            .await
            .map_err(map_loop_error)?;

        self.apply_turn_result(
            user,
            application_id,
            current_position,
            &result,
            "interview turn did not complete",
        )
        .await?;

        let updated_view = self
            .applications
            .get_view(user.id, application_id)
            .await
            .map_err(map_application_error)?;
        app_ctx.view = updated_view;
        let updated_session = self
            .sessions
            .load(app_ctx.view.application.session_id)
            .await
            .map_err(map_session_error)?;
        self.build_interview_view(&app_ctx, &updated_session, None)
    }

    async fn apply_turn_result(
        &self,
        user: &User,
        application_id: ApplicationId,
        current_position: u32,
        result: &TurnResult,
        default_failure: &str,
    ) -> Result<(), InterviewError> {
        if let Some(completion) = &result.stage_completion {
            match &completion.outcome {
                StageOutcome::Rejected => {
                    self.applications
                        .update_progress(
                            user.id,
                            application_id,
                            ApplicationStatus::Rejected,
                            current_position,
                            Utc::now(),
                        )
                        .await
                        .map_err(map_application_error)?;
                }
                StageOutcome::OfferPending { .. } => {
                    self.applications
                        .update_progress(
                            user.id,
                            application_id,
                            ApplicationStatus::Offer,
                            current_position,
                            Utc::now(),
                        )
                        .await
                        .map_err(map_application_error)?;
                }
                // 通过且存在下一阶段：保持当前阶段与 active，等待候选人接受或拒绝。
                StageOutcome::Advance { .. } => {}
            }
            info!(
                application_id = %application_id,
                stage_position = completion.record.stage_position,
                passed = completion.record.evaluation.passed,
                score = completion.record.evaluation.total.value(),
                "stage evaluation persisted"
            );
            return Ok(());
        }

        match result.reason {
            TurnEndReason::Done => Ok(()),
            TurnEndReason::Interrupted => Err(InterviewError::Cancelled),
            TurnEndReason::Error | TurnEndReason::MaxSteps => Err(InterviewError::TurnFailed(
                result
                    .error
                    .clone()
                    .unwrap_or_else(|| default_failure.to_owned()),
            )),
        }
    }

    #[instrument(
        name = "interview.decide_stage_transition",
        level = "debug",
        skip(self, user),
        fields(user_id = ?user.id, application_id = %application_id, accept)
    )]
    pub async fn decide_stage_transition(
        &self,
        user: &User,
        application_id: ApplicationId,
        accept: bool,
    ) -> Result<ApplicationView, InterviewError> {
        let mut app_ctx = self
            .applications
            .get_context(user.id, application_id)
            .await
            .map_err(map_application_error)?;
        let session = self
            .sessions
            .load(app_ctx.view.application.session_id)
            .await
            .map_err(map_session_error)?;
        self.reconcile_application(user, &mut app_ctx, &session)
            .await?;

        if app_ctx.view.application.status != ApplicationStatus::Active {
            return Err(InterviewError::InvalidState(
                "application is not active".to_owned(),
            ));
        }
        let Some(pending) = session.pending_transition.clone() else {
            return Err(InterviewError::InvalidState(
                "current stage has not passed evaluation for next stage decision".to_owned(),
            ));
        };
        if u32::from(pending.from_position) != app_ctx.view.application.stage_position {
            return Err(InterviewError::InvalidState(
                "application stage position does not match session state".to_owned(),
            ));
        }

        let decision = if accept {
            let Some(next_stage) = app_ctx.pipeline.get(pending.next_stage_position) else {
                return Err(InterviewError::InvalidState(
                    "next stage is no longer present in the job pipeline".to_owned(),
                ));
            };
            if next_stage.kind != pending.next_stage_kind {
                return Err(InterviewError::InvalidState(
                    "next stage kind changed in the job pipeline".to_owned(),
                ));
            }
            StageTransitionDecision::Accepted {
                next_stage_position: pending.next_stage_position,
                next_stage_kind: pending.next_stage_kind,
            }
        } else {
            StageTransitionDecision::Declined
        };

        self.agent
            .decide_stage_transition(app_ctx.view.application.session_id, decision)
            .await
            .map_err(map_loop_error)?;

        let (next_status, next_position) = if accept {
            (
                ApplicationStatus::Active,
                u32::from(pending.next_stage_position),
            )
        } else {
            (
                ApplicationStatus::Withdrawn,
                u32::from(pending.from_position),
            )
        };
        self.applications
            .update_progress(
                user.id,
                application_id,
                next_status,
                next_position,
                Utc::now(),
            )
            .await
            .map_err(map_application_error)?;

        info!(
            application_id = %application_id,
            from_position = pending.from_position,
            accept,
            next_status = next_status.as_str(),
            next_position,
            "stage transition decision applied"
        );
        self.applications
            .get_view(user.id, application_id)
            .await
            .map_err(map_application_error)
    }

    async fn build_turn_context(
        &self,
        user: &User,
        app_ctx: &ApplicationContext,
        session: &Session,
    ) -> Result<TurnContext, InterviewError> {
        let stage_position = u16::try_from(app_ctx.view.application.stage_position)
            .map_err(|_| InterviewError::InvalidState("stage position overflow".to_owned()))?;
        let stage = app_ctx
            .pipeline
            .get(stage_position)
            .cloned()
            .ok_or_else(|| {
                InterviewError::InvalidState("current stage not found in pipeline".to_owned())
            })?;
        let resume = match self
            .resumes
            .get(user.id, app_ctx.view.application.resume_id)
            .await
        {
            Ok(resume) => Some(resume),
            Err(ResumeError::NotFound) => None,
            Err(error) => return Err(InterviewError::backend("load resume for interview", error)),
        };
        let brief = build_stage_brief(app_ctx, resume.as_ref(), user);
        let prior = extract_prior_summaries(session, stage.position);
        let offer_policy = build_offer_policy(app_ctx);
        Ok(TurnContext {
            stage,
            pipeline: app_ctx.pipeline.clone(),
            brief,
            prior,
            offer_policy,
        })
    }

    /// 跨表崩溃自愈：会话事件先于投递行落库，若中途崩溃则按最新阶段事件补齐投递状态。
    async fn reconcile_application(
        &self,
        user: &User,
        app_ctx: &mut ApplicationContext,
        session: &Session,
    ) -> Result<(), InterviewError> {
        let app = &app_ctx.view.application;
        let last_event = session.events.iter().rev().find(|event| {
            matches!(
                event.kind,
                SessionEventKind::StageCompleted { .. }
                    | SessionEventKind::StageTransitionDecided { .. }
            )
        });
        let Some(event) = last_event else {
            return Ok(());
        };

        let target = match &event.kind {
            SessionEventKind::StageTransitionDecided {
                decision:
                    StageTransitionDecision::Accepted {
                        next_stage_position,
                        ..
                    },
                ..
            } if app.status == ApplicationStatus::Active
                && app.stage_position != u32::from(*next_stage_position) =>
            {
                Some((ApplicationStatus::Active, u32::from(*next_stage_position)))
            }
            SessionEventKind::StageTransitionDecided {
                stage_position,
                decision: StageTransitionDecision::Declined,
                ..
            } if app.status == ApplicationStatus::Active => {
                Some((ApplicationStatus::Withdrawn, u32::from(*stage_position)))
            }
            SessionEventKind::StageCompleted {
                stage_position,
                outcome: StageOutcome::Rejected,
                ..
            } if app.status == ApplicationStatus::Active => {
                Some((ApplicationStatus::Rejected, u32::from(*stage_position)))
            }
            SessionEventKind::StageCompleted {
                stage_position,
                outcome: StageOutcome::OfferPending { .. },
                ..
            } if app.status == ApplicationStatus::Active => {
                Some((ApplicationStatus::Offer, u32::from(*stage_position)))
            }
            _ => None,
        };

        if let Some((status, position)) = target {
            warn!(
                application_id = %app.id,
                status = status.as_str(),
                position,
                "reconciling application state from session event log"
            );
            self.applications
                .update_progress(user.id, app.id, status, position, Utc::now())
                .await
                .map_err(map_application_error)?;
            app_ctx.view = self
                .applications
                .get_view(user.id, app.id)
                .await
                .map_err(map_application_error)?;
        }
        Ok(())
    }

    fn build_interview_view(
        &self,
        app_ctx: &ApplicationContext,
        session: &Session,
        requested_position: Option<StagePosition>,
    ) -> Result<InterviewView, InterviewError> {
        let current_position = u16::try_from(app_ctx.view.application.stage_position)
            .map_err(|_| InterviewError::InvalidState("stage position overflow".to_owned()))?;
        let target_position = requested_position.unwrap_or(current_position);
        if target_position > current_position {
            return Err(InterviewError::InvalidState(
                "requested stage has not been reached yet".to_owned(),
            ));
        }
        let stage_def = app_ctx.pipeline.get(target_position).ok_or_else(|| {
            InterviewError::InvalidInput("stage position not found in pipeline".to_owned())
        })?;

        let projected = project_stage_events(session, stage_def);
        let is_current = target_position == current_position;
        let is_review = !is_current || app_ctx.view.application.status != ApplicationStatus::Active;
        let pending_transition =
            if is_current && app_ctx.view.application.status == ApplicationStatus::Active {
                session.pending_transition.as_ref().map(|pending| {
                    let next_stage_title = app_ctx
                        .pipeline
                        .get(pending.next_stage_position)
                        .map(|stage| stage.title.clone())
                        .unwrap_or_else(|| pending.next_stage_kind.as_str().to_owned());
                    PendingStageTransitionView {
                        from_position: pending.from_position,
                        from_kind: pending.from_kind,
                        next_stage_position: pending.next_stage_position,
                        next_stage_kind: pending.next_stage_kind,
                        next_stage_title,
                        score: pending.evaluation.total.value(),
                        pass_score: stage_def.rubric.pass_score.value(),
                        summary: pending.evaluation.summary.clone(),
                    }
                })
            } else {
                None
            };
        let needs_opening = is_current
            && stage_def.kind.requires_dialogue()
            && app_ctx.view.application.status == ApplicationStatus::Active
            && !session.stage_completed
            && !has_opening_in_stage(session);

        Ok(InterviewView {
            application: app_ctx.view.clone(),
            stage: InterviewStageView {
                position: stage_def.position,
                kind: stage_def.kind,
                title: stage_def.title.clone(),
                role: stage_def.kind.role(),
                min_rounds: stage_def.min_rounds,
                max_rounds: stage_def.max_rounds,
                pass_score: stage_def.rubric.pass_score.value(),
                focus: stage_def
                    .rubric
                    .dimensions
                    .iter()
                    .map(|dimension| dimension.label.clone())
                    .collect(),
                user_rounds: projected.user_rounds,
            },
            messages: projected.messages,
            evaluation: projected.evaluation,
            pending_transition,
            decision: projected.decision,
            needs_opening,
            is_review,
        })
    }
}

struct ProjectedStage {
    messages: Vec<InterviewMessageView>,
    user_rounds: usize,
    evaluation: Option<StageEvaluationView>,
    decision: Option<StageDecisionKind>,
}

fn project_stage_events(session: &Session, stage_def: &StageDefinition) -> ProjectedStage {
    let mut messages = Vec::new();
    let mut user_rounds = 0usize;
    let mut evaluation = None;
    let mut decision = None;

    // 评估回合内若模型先误回纯文本再经修复调用 complete_stage，屏蔽该评估回合的中间纯文本。
    let completed_turn_id = session.events.iter().find_map(|event| match &event.kind {
        SessionEventKind::StageCompleted {
            turn_id,
            stage_position,
            ..
        } if *stage_position == stage_def.position => Some(*turn_id),
        _ => None,
    });

    let mut cursor_position = match session.events.first().map(|event| &event.kind) {
        Some(SessionEventKind::SessionMeta { initial_stage, .. }) => initial_stage.position,
        _ => 0,
    };

    for event in &session.events {
        match &event.kind {
            SessionEventKind::UserMessage {
                turn_id,
                content,
                source: UserMessageSource::User,
            } if cursor_position == stage_def.position && stage_def.kind.requires_dialogue() => {
                user_rounds += 1;
                messages.push(InterviewMessageView {
                    seq: event.seq,
                    turn_id: turn_id.0,
                    role: InterviewMessageRole::User,
                    content: content.clone(),
                    at: event.at,
                });
            }
            SessionEventKind::AssistantMessage {
                turn_id,
                content,
                tool_calls,
                ..
            } if cursor_position == stage_def.position
                && stage_def.kind.requires_dialogue()
                && tool_calls.is_empty()
                && !content.trim().is_empty()
                && completed_turn_id != Some(*turn_id) =>
            {
                messages.push(InterviewMessageView {
                    seq: event.seq,
                    turn_id: turn_id.0,
                    role: InterviewMessageRole::Assistant,
                    content: content.clone(),
                    at: event.at,
                });
            }
            SessionEventKind::StageCompleted {
                stage_position,
                evaluation: eval,
                outcome,
                ..
            } if *stage_position == stage_def.position => {
                evaluation = Some(build_evaluation_view(stage_def, eval, outcome));
            }
            SessionEventKind::StageTransitionDecided {
                stage_position,
                decision: decided,
                ..
            } => {
                if *stage_position == stage_def.position {
                    decision = Some(match decided {
                        StageTransitionDecision::Accepted { .. } => StageDecisionKind::Accepted,
                        StageTransitionDecision::Declined => StageDecisionKind::Declined,
                    });
                }
                if let StageTransitionDecision::Accepted {
                    next_stage_position,
                    ..
                } = decided
                {
                    cursor_position = *next_stage_position;
                }
            }
            _ => {}
        }
    }

    ProjectedStage {
        messages,
        user_rounds,
        evaluation,
        decision,
    }
}

fn build_evaluation_view(
    stage_def: &StageDefinition,
    evaluation: &StageEvaluation,
    outcome: &StageOutcome,
) -> StageEvaluationView {
    let dimensions = evaluation
        .dimensions
        .iter()
        .map(|dim| {
            let meta = stage_def
                .rubric
                .dimensions
                .iter()
                .find(|expected| expected.key == dim.key);
            DimensionEvaluationView {
                key: dim.key.clone(),
                label: meta
                    .map(|item| item.label.clone())
                    .unwrap_or_else(|| dim.key.clone()),
                weight: meta.map_or(0, |item| item.weight),
                score: dim.score.value(),
                note: dim.note.clone(),
            }
        })
        .collect();
    let offer = match outcome {
        StageOutcome::OfferPending { offer } => Some(offer.clone()),
        StageOutcome::Advance { .. } | StageOutcome::Rejected => None,
    };
    StageEvaluationView {
        total: evaluation.total.value(),
        pass_score: stage_def.rubric.pass_score.value(),
        passed: evaluation.passed,
        summary: evaluation.summary.clone(),
        dimensions,
        offer,
    }
}

fn map_application_error(error: ApplicationError) -> InterviewError {
    match error {
        ApplicationError::NotFound
        | ApplicationError::JobUnavailable
        | ApplicationError::ResumeNotFound
        | ApplicationError::SessionNotFound => InterviewError::NotFound,
        ApplicationError::Conflict | ApplicationError::InvalidState(_) => {
            InterviewError::InvalidState(error.to_string())
        }
        ApplicationError::Backend { message, source } => {
            InterviewError::Backend { message, source }
        }
    }
}

fn map_session_error(error: SessionError) -> InterviewError {
    match error {
        SessionError::NotFound => InterviewError::NotFound,
        SessionError::Conflict => InterviewError::SessionBusy,
        SessionError::InvalidEvent(reason) => InterviewError::InvalidState(reason),
        SessionError::Corrupt(reason) => InterviewError::Backend {
            message: format!("corrupt session: {reason}"),
            source: None,
        },
        SessionError::Backend { message, source } => InterviewError::Backend { message, source },
    }
}

fn map_loop_error(error: LoopError) -> InterviewError {
    match error {
        LoopError::SessionBusy => InterviewError::SessionBusy,
        LoopError::Session(err) => map_session_error(err),
        LoopError::StageMismatch { .. }
        | LoopError::StageAlreadyCompleted
        | LoopError::UnsupportedStageOperation { .. } => {
            InterviewError::InvalidState(error.to_string())
        }
    }
}
