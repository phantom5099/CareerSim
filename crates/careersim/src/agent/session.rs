//! 会话、事件信封与事件类型（事件 v3）。

use std::{fmt, str::FromStr, sync::Arc};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::{info, instrument};
use uuid::Uuid;

use super::{role::Role, tool::ToolCall};
use crate::{
    llm::client::TokenUsage,
    pipeline::{
        model::{StageKind, StageOutcome, StagePosition},
        rubric::StageEvaluation,
    },
    store::{
        AppendBatch, EVENT_VERSION, ExpectedState, SessionStore, StoreError, StoredEvent,
        StoredSession,
    },
};

/// 投递归属标识；事件绑定自描述用，不构成第二份状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApplicationId(Uuid);

impl ApplicationId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    pub fn into_uuid(self) -> Uuid {
        self.0
    }
}

impl fmt::Display for ApplicationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for ApplicationId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(Uuid);

impl SessionId {
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }

    pub fn into_uuid(self) -> Uuid {
        self.0
    }

    pub fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for SessionId {
    type Err = uuid::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value).map(Self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(pub u64);

/// 会话与业务聚合的绑定；不携带阶段，阶段由事件折叠得出。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionBinding {
    /// 流水线阶段会话；每个投递同一时刻只有一个进行中的阶段会话。
    ApplicationStage { application_id: ApplicationId },
}

impl SessionBinding {
    /// 归属的投递标识。
    pub fn application_id(self) -> ApplicationId {
        match self {
            Self::ApplicationStage { application_id } => application_id,
        }
    }
}

/// 阶段引用：流程位置 + 类型；类型决定角色与执行策略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageRef {
    pub position: StagePosition,
    pub kind: StageKind,
}

/// 候选人对“评估通过后的下一阶段”做出的决定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StageTransitionDecision {
    Accepted {
        next_stage_position: StagePosition,
        next_stage_kind: StageKind,
    },
    Declined,
}

/// 当前阶段已评估通过且存在下一阶段、等待候选人接受或拒绝的待决状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStageTransition {
    pub from_position: StagePosition,
    pub from_kind: StageKind,
    pub next_stage_position: StagePosition,
    pub next_stage_kind: StageKind,
    pub evaluation: StageEvaluation,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEvent {
    pub v: u32,
    pub seq: u64,
    pub at: DateTime<Utc>,
    #[serde(flatten)]
    pub kind: SessionEventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEventKind {
    SessionMeta {
        session_id: SessionId,
        binding: SessionBinding,
        initial_stage: StageRef,
    },
    TurnStarted {
        turn_id: TurnId,
    },
    UserMessage {
        turn_id: TurnId,
        content: String,
        source: UserMessageSource,
    },
    AssistantMessage {
        turn_id: TurnId,
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
        #[serde(skip_serializing_if = "Option::is_none")]
        usage: Option<TokenUsage>,
    },
    ToolResult {
        turn_id: TurnId,
        tool_call_id: String,
        status: ToolStatus,
        output: String,
    },
    TurnEnded {
        turn_id: TurnId,
        reason: TurnEndReason,
        steps: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StageCompleted {
        turn_id: TurnId,
        /// 完成的阶段位置；必须等于会话当前阶段。
        stage_position: StagePosition,
        /// 完成阶段的类型。
        stage_kind: StageKind,
        /// 服务端评估结论。
        evaluation: StageEvaluation,
        /// 转移结果。
        outcome: StageOutcome,
    },
    StageTransitionDecided {
        /// 做出决策时所处的已通过阶段位置。
        stage_position: StagePosition,
        /// 做出决策时所处的已通过阶段类型。
        stage_kind: StageKind,
        /// 候选人选择接受进入下一阶段，或拒绝后续流程。
        decision: StageTransitionDecision,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserMessageSource {
    User,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Ok,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEndReason {
    Done,
    MaxSteps,
    Interrupted,
    Error,
}

pub(crate) fn event_turn_id(kind: &SessionEventKind) -> Option<TurnId> {
    match kind {
        SessionEventKind::SessionMeta { .. } | SessionEventKind::StageTransitionDecided { .. } => {
            None
        }
        SessionEventKind::TurnStarted { turn_id }
        | SessionEventKind::UserMessage { turn_id, .. }
        | SessionEventKind::AssistantMessage { turn_id, .. }
        | SessionEventKind::ToolResult { turn_id, .. }
        | SessionEventKind::TurnEnded { turn_id, .. }
        | SessionEventKind::StageCompleted { turn_id, .. } => Some(*turn_id),
    }
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: SessionId,
    pub binding: SessionBinding,
    /// 事件折叠出的当前阶段；阶段切换仅由候选人接受下一流程的决策驱动。
    pub current_stage: StageRef,
    /// 当前阶段是否已写入 `StageCompleted` 终态。
    pub stage_completed: bool,
    /// 当前阶段评估通过后等待候选人接受/拒绝的下一阶段信息。
    pub pending_transition: Option<PendingStageTransition>,
    pub events: Vec<SessionEvent>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_seq: u64,
    pub last_turn_id: TurnId,
}

impl Session {
    pub fn role(&self) -> Role {
        self.current_stage.kind.role()
    }

    /// 最后一个回合只有 `turn_started`、没有 `turn_ended` 时返回它的编号。
    pub fn dangling_turn(&self) -> Option<TurnId> {
        if self.last_turn_id.0 == 0 {
            return None;
        }

        let mut started = false;
        let mut ended = false;
        for event in &self.events {
            if event_turn_id(&event.kind) != Some(self.last_turn_id) {
                continue;
            }
            match event.kind {
                SessionEventKind::TurnStarted { .. } => started = true,
                SessionEventKind::TurnEnded { .. } => ended = true,
                _ => {}
            }
        }

        (started && !ended).then_some(self.last_turn_id)
    }

    /// 把已落库的事件折叠进内存视图；阶段推进只由候选人接受决策驱动。
    pub(crate) fn absorb(&mut self, events: &[SessionEvent]) {
        for event in events {
            match &event.kind {
                SessionEventKind::StageCompleted {
                    stage_position,
                    stage_kind,
                    evaluation,
                    outcome,
                    ..
                } => {
                    self.stage_completed = true;
                    self.pending_transition = match outcome {
                        StageOutcome::Advance {
                            next_stage_position,
                            next_stage_kind,
                        } => Some(PendingStageTransition {
                            from_position: *stage_position,
                            from_kind: *stage_kind,
                            next_stage_position: *next_stage_position,
                            next_stage_kind: *next_stage_kind,
                            evaluation: evaluation.clone(),
                        }),
                        StageOutcome::OfferPending { .. } | StageOutcome::Rejected => None,
                    };
                }
                SessionEventKind::StageTransitionDecided { decision, .. } => {
                    self.pending_transition = None;
                    match decision {
                        StageTransitionDecision::Accepted {
                            next_stage_position,
                            next_stage_kind,
                        } => {
                            self.current_stage = StageRef {
                                position: *next_stage_position,
                                kind: *next_stage_kind,
                            };
                            self.stage_completed = false;
                        }
                        StageTransitionDecision::Declined => {
                            self.stage_completed = true;
                        }
                    }
                }
                _ => {}
            }
            if let Some(turn_id) = event_turn_id(&event.kind) {
                self.last_turn_id = self.last_turn_id.max(turn_id);
            }
            self.last_seq = self.last_seq.max(event.seq);
            self.events.push(event.clone());
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: SessionId,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub last_seq: u64,
    pub last_turn_id: TurnId,
}

/// 一次阶段完成的评估记录；事件之外的服务层视图。
#[derive(Debug, Clone, PartialEq)]
pub struct StageEvaluationRecord {
    pub turn_id: TurnId,
    pub stage_position: StagePosition,
    pub stage_kind: StageKind,
    pub evaluation: StageEvaluation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StageCompletion {
    pub turn_id: TurnId,
    pub record: StageEvaluationRecord,
    pub outcome: StageOutcome,
}

/// `SessionService::complete_stage` 的入参：把评估回合的事件批次一次写入。
#[derive(Debug, Clone)]
pub struct CompleteStageBatch {
    pub turn_id: TurnId,
    pub steps: u32,
    pub assistant_content: String,
    pub assistant_tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
    /// 控制动作的 tool_call_id；工具结果回填给它。
    pub control_call_id: String,
    pub record: StageEvaluationRecord,
    pub outcome: StageOutcome,
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("session not found")]
    NotFound,
    #[error("session state changed concurrently")]
    Conflict,
    #[error("corrupt session: {0}")]
    Corrupt(String),
    #[error("invalid event batch: {0}")]
    InvalidEvent(String),
    #[error("store backend error: {message}")]
    Backend {
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
}

impl SessionError {
    fn backend(message: impl Into<String>) -> Self {
        Self::Backend {
            message: message.into(),
            source: None,
        }
    }

    fn backend_with_source(
        message: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Backend {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}

impl From<StoreError> for SessionError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::NotFound => Self::NotFound,
            StoreError::Conflict => Self::Conflict,
            StoreError::Corrupt(message) => Self::Corrupt(message),
            StoreError::Backend { message, source } => Self::Backend { message, source },
        }
    }
}

/// 单个事件 payload 的大小上限（plan/02 §10.1 第 5 条）。
const MAX_EVENT_PAYLOAD_BYTES: usize = 64 * 1024;

/// 校验一个追加批次是否满足事件顺序、阶段归属与待决推进约束。
fn validate_batch(session: &Session, events: &[SessionEventKind]) -> Result<(), SessionError> {
    let current = &session.current_stage;
    let stage_completed = session.stage_completed;
    let pending_next = session.pending_transition.as_ref().map(|pending| StageRef {
        position: pending.next_stage_position,
        kind: pending.next_stage_kind,
    });
    for (index, event) in events.iter().enumerate() {
        match event {
            SessionEventKind::SessionMeta { .. } => {
                return Err(SessionError::InvalidEvent(
                    "session_meta is only written by create".to_owned(),
                ));
            }
            SessionEventKind::TurnStarted { .. } => {
                if stage_completed {
                    return Err(SessionError::InvalidEvent(
                        "cannot start a turn after stage is completed".to_owned(),
                    ));
                }
            }
            SessionEventKind::StageCompleted {
                stage_position,
                stage_kind,
                outcome,
                ..
            } => {
                if index + 1 != events.len() {
                    return Err(SessionError::InvalidEvent(
                        "stage_completed must be the last event".to_owned(),
                    ));
                }
                if stage_completed {
                    return Err(SessionError::InvalidEvent(
                        "current stage is already completed".to_owned(),
                    ));
                }
                if stage_position != &current.position {
                    return Err(SessionError::InvalidEvent(format!(
                        "stage_completed for {stage_position} but current stage is {}",
                        current.position
                    )));
                }
                if stage_kind != &current.kind {
                    return Err(SessionError::InvalidEvent(format!(
                        "stage_completed for kind {stage_kind:?} but current stage is {:?}",
                        current.kind
                    )));
                }
                if let StageOutcome::Advance {
                    next_stage_position,
                    ..
                } = outcome
                    && next_stage_position == &current.position
                {
                    return Err(SessionError::InvalidEvent(
                        "advance next_stage_position must differ from the current stage".to_owned(),
                    ));
                }
            }
            SessionEventKind::StageTransitionDecided {
                stage_position,
                stage_kind,
                decision,
            } => {
                if index + 1 != events.len() {
                    return Err(SessionError::InvalidEvent(
                        "stage_transition_decided must be the last event".to_owned(),
                    ));
                }
                let Some(expected_next) = &pending_next else {
                    return Err(SessionError::InvalidEvent(
                        "no pending stage transition to decide".to_owned(),
                    ));
                };
                if stage_position != &current.position || stage_kind != &current.kind {
                    return Err(SessionError::InvalidEvent(format!(
                        "stage_transition_decided for {stage_position}:{stage_kind:?} but current stage is {}:{:?}",
                        current.position, current.kind
                    )));
                }
                if let StageTransitionDecision::Accepted {
                    next_stage_position,
                    next_stage_kind,
                } = decision
                    && (*next_stage_position != expected_next.position
                        || *next_stage_kind != expected_next.kind)
                {
                    return Err(SessionError::InvalidEvent(
                        "accepted stage transition does not match pending stage".to_owned(),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn max_turn_id(events: &[SessionEventKind]) -> Option<TurnId> {
    events.iter().filter_map(event_turn_id).max()
}

fn decode_event(stored: StoredEvent) -> Result<SessionEvent, SessionError> {
    if stored.v != EVENT_VERSION {
        return Err(SessionError::Corrupt(format!(
            "unsupported event version {} at seq {}",
            stored.v, stored.seq
        )));
    }

    let kind = serde_json::from_value(stored.kind).map_err(|err| {
        SessionError::Corrupt(format!(
            "invalid event payload at seq {}: {err}",
            stored.seq
        ))
    })?;

    Ok(SessionEvent {
        v: stored.v,
        seq: stored.seq,
        at: stored.at,
        kind,
    })
}

fn summary_from_row(row: StoredSession) -> Result<SessionSummary, SessionError> {
    Ok(SessionSummary {
        id: SessionId::from_uuid(row.id),
        created_at: row.created_at,
        updated_at: row.updated_at,
        last_seq: row.last_seq,
        last_turn_id: TurnId(row.last_turn_id),
    })
}

/// 折叠落库行与事件，并校验缓存字段和事件日志一致。
fn fold_session(
    row: StoredSession,
    stored_events: Vec<StoredEvent>,
) -> Result<Session, SessionError> {
    let id = SessionId::from_uuid(row.id);
    let events = stored_events
        .into_iter()
        .map(decode_event)
        .collect::<Result<Vec<_>, _>>()?;

    let first = events
        .first()
        .ok_or_else(|| SessionError::Corrupt("event log is empty".to_owned()))?;

    let binding;
    let mut current_stage = match &first.kind {
        SessionEventKind::SessionMeta {
            session_id,
            binding: event_binding,
            initial_stage,
        } if first.seq == 0 => {
            if *session_id != id {
                return Err(SessionError::Corrupt(
                    "session_meta has a different session_id".to_owned(),
                ));
            }
            binding = *event_binding;
            initial_stage.clone()
        }
        SessionEventKind::SessionMeta { .. } => {
            return Err(SessionError::Corrupt(
                "session_meta must be the first event (seq = 0)".to_owned(),
            ));
        }
        _ => {
            return Err(SessionError::Corrupt(
                "first event is not session_meta".to_owned(),
            ));
        }
    };

    let mut stage_completed = false;
    let mut pending_transition: Option<PendingStageTransition> = None;
    let mut max_turn = TurnId(0);
    let mut previous_seq = None;
    for event in &events {
        if let Some(previous) = previous_seq
            && event.seq != previous + 1
        {
            return Err(SessionError::Corrupt(format!(
                "event seq is not contiguous at {}",
                event.seq
            )));
        }
        previous_seq = Some(event.seq);

        match &event.kind {
            SessionEventKind::StageCompleted {
                stage_position,
                stage_kind,
                evaluation,
                outcome,
                ..
            } => {
                if stage_completed {
                    return Err(SessionError::Corrupt(format!(
                        "duplicate stage_completed for {stage_position}"
                    )));
                }
                if *stage_position != current_stage.position || *stage_kind != current_stage.kind {
                    return Err(SessionError::Corrupt(format!(
                        "stage_completed for {stage_position} while the log is at {}",
                        current_stage.position
                    )));
                }
                stage_completed = true;
                pending_transition = match outcome {
                    StageOutcome::Advance {
                        next_stage_position,
                        next_stage_kind,
                    } => Some(PendingStageTransition {
                        from_position: *stage_position,
                        from_kind: *stage_kind,
                        next_stage_position: *next_stage_position,
                        next_stage_kind: *next_stage_kind,
                        evaluation: evaluation.clone(),
                    }),
                    StageOutcome::OfferPending { .. } | StageOutcome::Rejected => None,
                };
            }
            SessionEventKind::StageTransitionDecided {
                stage_position,
                stage_kind,
                decision,
            } => {
                let Some(pending) = pending_transition.take() else {
                    return Err(SessionError::Corrupt(
                        "stage_transition_decided without a pending transition".to_owned(),
                    ));
                };
                if *stage_position != current_stage.position || *stage_kind != current_stage.kind {
                    return Err(SessionError::Corrupt(format!(
                        "stage_transition_decided for {stage_position} while the log is at {}",
                        current_stage.position
                    )));
                }
                match decision {
                    StageTransitionDecision::Accepted {
                        next_stage_position,
                        next_stage_kind,
                    } => {
                        if *next_stage_position != pending.next_stage_position
                            || *next_stage_kind != pending.next_stage_kind
                        {
                            return Err(SessionError::Corrupt(
                                "stage_transition_decided accepted stage does not match pending"
                                    .to_owned(),
                            ));
                        }
                        current_stage = StageRef {
                            position: *next_stage_position,
                            kind: *next_stage_kind,
                        };
                        stage_completed = false;
                    }
                    StageTransitionDecision::Declined => {
                        stage_completed = true;
                    }
                }
            }
            _ => {}
        }
        if let Some(turn_id) = event_turn_id(&event.kind) {
            max_turn = max_turn.max(turn_id);
        }
    }

    let actual_last_seq = previous_seq.unwrap_or(0);
    if row.last_seq != actual_last_seq {
        return Err(SessionError::Corrupt(format!(
            "last_seq is {} but the event log ends at {actual_last_seq}",
            row.last_seq
        )));
    }
    let last_turn_id = TurnId(row.last_turn_id);
    if last_turn_id != max_turn {
        return Err(SessionError::Corrupt(format!(
            "last_turn_id is {} but the event log ends at {}",
            last_turn_id.0, max_turn.0
        )));
    }
    Ok(Session {
        id,
        binding,
        current_stage,
        stage_completed,
        pending_transition,
        events,
        created_at: row.created_at,
        updated_at: row.updated_at,
        last_seq: row.last_seq,
        last_turn_id,
    })
}

/// 最后一个已接受的阶段切换决策之后的事件起点；当前阶段的事件区间起点。
pub(crate) fn stage_started_at(session: &Session) -> usize {
    session
        .events
        .iter()
        .rposition(|event| {
            matches!(
                event.kind,
                SessionEventKind::StageTransitionDecided {
                    decision: StageTransitionDecision::Accepted { .. },
                    ..
                }
            )
        })
        .map_or(0, |index| index + 1)
}

/// 当前阶段内面向候选人的有效助手回复数（不含工具调用中间步和空回复）；`max_rounds` 与评估轮触发依据。
pub(crate) fn assistant_count_in_stage(session: &Session) -> usize {
    let start = stage_started_at(session);
    session.events[start..]
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                SessionEventKind::AssistantMessage {
                    content,
                    tool_calls,
                    ..
                } if tool_calls.is_empty() && !content.trim().is_empty()
            )
        })
        .count()
}

/// 当前阶段内的候选人消息数（不含系统开场引导）；`min_rounds` 校验与轮次注一致。
pub(crate) fn user_round_in_stage(session: &Session) -> usize {
    let start = stage_started_at(session);
    session.events[start..]
        .iter()
        .filter(|event| {
            matches!(
                event.kind,
                SessionEventKind::UserMessage {
                    source: UserMessageSource::User,
                    ..
                }
            )
        })
        .count()
}

/// 当前阶段是否已经产出开场提问或已有候选人消息。
pub(crate) fn has_opening_in_stage(session: &Session) -> bool {
    let start = stage_started_at(session);
    session.events[start..]
        .iter()
        .any(|event| match &event.kind {
            SessionEventKind::AssistantMessage {
                content,
                tool_calls,
                ..
            } => tool_calls.is_empty() && !content.trim().is_empty(),
            SessionEventKind::UserMessage {
                source: UserMessageSource::User,
                ..
            } => true,
            _ => false,
        })
}

/// 会话事件的持久化入口。
///
/// 回合事件如何追加、半截回合如何修复、阶段完成如何与回合事件同批写入，
/// 都由实现决定；`AgentLoop` 只依赖本 trait。
#[async_trait]
pub trait SessionService: Send + Sync {
    /// 创建会话并写入绑定与首阶段。
    async fn create(
        &self,
        binding: SessionBinding,
        initial_stage: StageRef,
    ) -> Result<Session, SessionError>;

    async fn load(&self, id: SessionId) -> Result<Session, SessionError>;

    /// 列出最近的会话摘要。
    async fn list(&self, limit: usize) -> Result<Vec<SessionSummary>, SessionError>;

    /// 删除会话及其事件日志。
    async fn delete(&self, id: SessionId) -> Result<(), SessionError>;

    /// 追加一批事件并把落库结果折叠进内存视图。
    async fn append(
        &self,
        session: &mut Session,
        events: &[SessionEventKind],
    ) -> Result<(), SessionError>;

    /// 修复上一进程遗留的半截回合，然后写入新回合的 `turn_started`。
    async fn start_turn(&self, session: &mut Session) -> Result<TurnId, SessionError>;

    async fn record_user_message(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        content: String,
    ) -> Result<(), SessionError>;

    async fn record_system_message(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        content: String,
    ) -> Result<(), SessionError>;

    async fn record_assistant_message(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        content: String,
        tool_calls: Vec<ToolCall>,
        usage: Option<TokenUsage>,
    ) -> Result<(), SessionError>;

    async fn record_tool_results(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        results: &[(String, ToolStatus, String)],
    ) -> Result<(), SessionError>;

    async fn end_turn(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        reason: TurnEndReason,
        steps: u32,
        error: Option<String>,
    ) -> Result<(), SessionError>;

    /// 把评估结论与阶段完成批次一次性写入：助手消息、控制动作工具结果、
    /// 回合终止与 `StageCompleted` 同批落库；返回服务层评估记录。
    async fn complete_stage(
        &self,
        session: &mut Session,
        batch: CompleteStageBatch,
    ) -> Result<StageCompletion, SessionError>;

    /// 记录候选人对“已通过阶段进入下一流程”的接受或拒绝决策。
    async fn decide_stage_transition(
        &self,
        session: &mut Session,
        decision: StageTransitionDecision,
    ) -> Result<(), SessionError>;
}

/// 基于 `SessionStore` 的会话服务实现。
#[derive(Clone)]
pub struct StoreSessionService {
    store: Arc<dyn SessionStore>,
}

const SESSION_ID_RETRIES: usize = 3;

impl StoreSessionService {
    pub(crate) fn new(store: Arc<dyn SessionStore>) -> Self {
        Self { store }
    }

    /// 最后一个回合缺少 `turn_ended` 时补写 `interrupted` 终态。
    async fn repair_dangling(&self, session: &mut Session) -> Result<(), SessionError> {
        let Some(turn_id) = session.dangling_turn() else {
            return Ok(());
        };

        self.append(
            session,
            &[SessionEventKind::TurnEnded {
                turn_id,
                reason: TurnEndReason::Interrupted,
                steps: 0,
                error: None,
            }],
        )
        .await?;
        info!(
            session_id = %session.id,
            turn_id = turn_id.0,
            "repaired dangling turn"
        );
        Ok(())
    }
}

#[async_trait]
impl SessionService for StoreSessionService {
    #[instrument(
        name = "session.create",
        level = "debug",
        skip(self, binding, initial_stage),
        fields(stage = %initial_stage.position)
    )]
    async fn create(
        &self,
        binding: SessionBinding,
        initial_stage: StageRef,
    ) -> Result<Session, SessionError> {
        for _ in 0..SESSION_ID_RETRIES {
            let id = SessionId::generate();
            let meta = SessionEventKind::SessionMeta {
                session_id: id,
                binding,
                initial_stage: initial_stage.clone(),
            };
            let payload = serde_json::to_value(&meta)
                .map_err(|err| SessionError::backend_with_source("encode session_meta", err))?;

            match self.store.create(id.into_uuid(), payload).await {
                Ok((row, event)) => return fold_session(row, vec![event]),
                Err(StoreError::Conflict) => continue,
                Err(err) => return Err(err.into()),
            }
        }

        Err(SessionError::backend(
            "could not allocate a unique session id",
        ))
    }

    #[instrument(name = "session.load", level = "debug", skip(self), fields(session_id = %id))]
    async fn load(&self, id: SessionId) -> Result<Session, SessionError> {
        let (row, events) = self.store.load(id.into_uuid()).await?;
        fold_session(row, events)
    }

    #[instrument(name = "session.list", level = "debug", skip(self), fields(limit))]
    async fn list(&self, limit: usize) -> Result<Vec<SessionSummary>, SessionError> {
        self.store
            .list(limit)
            .await?
            .into_iter()
            .map(summary_from_row)
            .collect()
    }

    #[instrument(name = "session.delete", level = "debug", skip(self), fields(session_id = %id))]
    async fn delete(&self, id: SessionId) -> Result<(), SessionError> {
        Ok(self.store.delete(id.into_uuid()).await?)
    }

    #[instrument(
        name = "session.append",
        level = "debug",
        skip(self, session, events),
        fields(
            session_id = %session.id,
            event_count = events.len(),
            stage = %session.current_stage.position,
            last_seq = session.last_seq
        )
    )]
    async fn append(
        &self,
        session: &mut Session,
        events: &[SessionEventKind],
    ) -> Result<(), SessionError> {
        if events.is_empty() {
            return Ok(());
        }

        validate_batch(session, events)?;
        let last_turn_id = max_turn_id(events).map_or(0, |turn_id| turn_id.0);
        let mut payloads = Vec::with_capacity(events.len());
        for event in events {
            let payload = serde_json::to_value(event)
                .map_err(|err| SessionError::backend_with_source("encode event", err))?;
            let size = serde_json::to_vec(&payload)
                .map_err(|err| SessionError::backend_with_source("measure event payload", err))?
                .len();
            if size > MAX_EVENT_PAYLOAD_BYTES {
                return Err(SessionError::InvalidEvent(format!(
                    "event payload is {size} bytes, limit is {MAX_EVENT_PAYLOAD_BYTES}"
                )));
            }
            payloads.push(payload);
        }

        let stored = self
            .store
            .append(
                session.id.into_uuid(),
                AppendBatch {
                    expected: ExpectedState {
                        last_seq: session.last_seq,
                    },
                    events: &payloads,
                    last_turn_id,
                },
            )
            .await?;

        let events = stored
            .into_iter()
            .map(decode_event)
            .collect::<Result<Vec<_>, _>>()?;
        session.absorb(&events);
        Ok(())
    }

    #[instrument(
        name = "session.start_turn",
        level = "debug",
        skip(self, session),
        fields(session_id = %session.id, last_turn_id = session.last_turn_id.0)
    )]
    async fn start_turn(&self, session: &mut Session) -> Result<TurnId, SessionError> {
        self.repair_dangling(session).await?;

        let turn_id = TurnId(session.last_turn_id.0 + 1);
        self.append(session, &[SessionEventKind::TurnStarted { turn_id }])
            .await?;
        Ok(turn_id)
    }

    #[instrument(
        name = "session.record_user_message",
        level = "debug",
        skip(self, session, content),
        fields(session_id = %session.id, turn_id = turn_id.0)
    )]
    async fn record_user_message(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        content: String,
    ) -> Result<(), SessionError> {
        self.append(
            session,
            &[SessionEventKind::UserMessage {
                turn_id,
                content,
                source: UserMessageSource::User,
            }],
        )
        .await
    }

    #[instrument(
        name = "session.record_system_message",
        level = "debug",
        skip(self, session, content),
        fields(session_id = %session.id, turn_id = turn_id.0)
    )]
    async fn record_system_message(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        content: String,
    ) -> Result<(), SessionError> {
        self.append(
            session,
            &[SessionEventKind::UserMessage {
                turn_id,
                content,
                source: UserMessageSource::System,
            }],
        )
        .await
    }

    #[instrument(
        name = "session.record_assistant_message",
        level = "debug",
        skip(self, session, content, tool_calls, usage),
        fields(session_id = %session.id, turn_id = turn_id.0)
    )]
    async fn record_assistant_message(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        content: String,
        tool_calls: Vec<ToolCall>,
        usage: Option<TokenUsage>,
    ) -> Result<(), SessionError> {
        self.append(
            session,
            &[SessionEventKind::AssistantMessage {
                turn_id,
                content,
                tool_calls,
                usage,
            }],
        )
        .await
    }

    #[instrument(
        name = "session.record_tool_results",
        level = "debug",
        skip(self, session, results),
        fields(session_id = %session.id, turn_id = turn_id.0, result_count = results.len())
    )]
    async fn record_tool_results(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        results: &[(String, ToolStatus, String)],
    ) -> Result<(), SessionError> {
        let events = results
            .iter()
            .map(
                |(tool_call_id, status, output)| SessionEventKind::ToolResult {
                    turn_id,
                    tool_call_id: tool_call_id.clone(),
                    status: *status,
                    output: output.clone(),
                },
            )
            .collect::<Vec<_>>();
        self.append(session, &events).await
    }

    #[instrument(
        name = "session.end_turn",
        level = "debug",
        skip(self, session, error),
        fields(session_id = %session.id, turn_id = turn_id.0, reason = ?reason, steps)
    )]
    async fn end_turn(
        &self,
        session: &mut Session,
        turn_id: TurnId,
        reason: TurnEndReason,
        steps: u32,
        error: Option<String>,
    ) -> Result<(), SessionError> {
        self.append(
            session,
            &[SessionEventKind::TurnEnded {
                turn_id,
                reason,
                steps,
                error,
            }],
        )
        .await
    }

    #[instrument(
        name = "session.complete_stage",
        level = "debug",
        skip(self, session, batch),
        fields(session_id = %session.id, turn_id = batch.turn_id.0, steps = batch.steps)
    )]
    async fn complete_stage(
        &self,
        session: &mut Session,
        batch: CompleteStageBatch,
    ) -> Result<StageCompletion, SessionError> {
        // 评估回合进行中，不做半截回合修复；`start_turn` 已负责。
        let record = batch.record;
        let outcome = batch.outcome;
        self.append(
            session,
            &[
                SessionEventKind::AssistantMessage {
                    turn_id: batch.turn_id,
                    content: batch.assistant_content,
                    tool_calls: batch.assistant_tool_calls,
                    usage: batch.usage,
                },
                SessionEventKind::ToolResult {
                    turn_id: batch.turn_id,
                    tool_call_id: batch.control_call_id,
                    status: ToolStatus::Ok,
                    output: "{\"accepted\":true}".to_owned(),
                },
                SessionEventKind::TurnEnded {
                    turn_id: batch.turn_id,
                    reason: TurnEndReason::Done,
                    steps: batch.steps,
                    error: None,
                },
                SessionEventKind::StageCompleted {
                    turn_id: record.turn_id,
                    stage_position: record.stage_position,
                    stage_kind: record.stage_kind,
                    evaluation: record.evaluation.clone(),
                    outcome: outcome.clone(),
                },
            ],
        )
        .await?;

        Ok(StageCompletion {
            turn_id: record.turn_id,
            record,
            outcome,
        })
    }

    #[instrument(
        name = "session.decide_stage_transition",
        level = "debug",
        skip(self, session, decision),
        fields(session_id = %session.id, stage = %session.current_stage.position)
    )]
    async fn decide_stage_transition(
        &self,
        session: &mut Session,
        decision: StageTransitionDecision,
    ) -> Result<(), SessionError> {
        let stage_position = session.current_stage.position;
        let stage_kind = session.current_stage.kind;
        self.append(
            session,
            &[SessionEventKind::StageTransitionDecided {
                stage_position,
                stage_kind,
                decision,
            }],
        )
        .await
    }
}

#[cfg(test)]
mod tests;
