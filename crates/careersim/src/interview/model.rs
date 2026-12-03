//! 面试编排视图与错误类型。

use chrono::{DateTime, Utc};

use crate::{
    agent::role::Role,
    application::{ApplicationView, PendingStageTransitionView},
    pipeline::model::{OfferTerms, StageKind, StagePosition},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterviewMessageRole {
    Assistant,
    User,
}

impl InterviewMessageRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::User => "user",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterviewMessageView {
    pub seq: u64,
    pub turn_id: u64,
    pub role: InterviewMessageRole,
    pub content: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DimensionEvaluationView {
    pub key: String,
    pub label: String,
    pub weight: u16,
    pub score: u8,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageEvaluationView {
    pub total: u8,
    pub pass_score: u8,
    pub passed: bool,
    pub summary: String,
    pub dimensions: Vec<DimensionEvaluationView>,
    pub offer: Option<OfferTerms>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageDecisionKind {
    Accepted,
    Declined,
}

impl StageDecisionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Declined => "declined",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterviewStageView {
    pub position: StagePosition,
    pub kind: StageKind,
    pub title: String,
    pub role: Role,
    pub min_rounds: u8,
    pub max_rounds: u8,
    pub pass_score: u8,
    pub focus: Vec<String>,
    pub user_rounds: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterviewView {
    pub application: ApplicationView,
    pub stage: InterviewStageView,
    pub messages: Vec<InterviewMessageView>,
    pub evaluation: Option<StageEvaluationView>,
    pub pending_transition: Option<PendingStageTransitionView>,
    pub decision: Option<StageDecisionKind>,
    pub needs_opening: bool,
    pub is_review: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum InterviewError {
    #[error("application or interview session not found")]
    NotFound,
    #[error("interview session is currently busy")]
    SessionBusy,
    #[error("invalid interview input: {0}")]
    InvalidInput(String),
    #[error("invalid interview state: {0}")]
    InvalidState(String),
    #[error("interview turn cancelled")]
    Cancelled,
    #[error("interview model turn failed: {0}")]
    TurnFailed(String),
    #[error("interview backend error: {message}")]
    Backend {
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
}

impl InterviewError {
    pub(crate) fn backend(
        message: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self::Backend {
            message: message.into(),
            source: Some(Box::new(source)),
        }
    }
}
