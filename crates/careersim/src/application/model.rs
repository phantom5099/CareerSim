//! 投递领域模型。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use crate::agent::session::ApplicationId;
use crate::{
    account::model::UserId,
    agent::session::SessionId,
    catalog::model::{CompanyId, JobId, JobType},
    pipeline::model::{PipelineDefinition, StageKind, StagePosition},
    resume::model::ResumeId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationStatus {
    Active,
    Rejected,
    Offer,
    Withdrawn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OfferResponseStatus {
    Pending,
    Accepted,
    Declined,
}

impl OfferResponseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Declined => "declined",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "accepted" => Some(Self::Accepted),
            "declined" => Some(Self::Declined),
            _ => None,
        }
    }
}

impl ApplicationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Rejected => "rejected",
            Self::Offer => "offer",
            Self::Withdrawn => "withdrawn",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "rejected" => Some(Self::Rejected),
            "offer" => Some(Self::Offer),
            "withdrawn" => Some(Self::Withdrawn),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    pub id: ApplicationId,
    pub user_id: UserId,
    pub job_id: JobId,
    pub resume_id: ResumeId,
    pub session_id: SessionId,
    pub status: ApplicationStatus,
    pub offer_response_status: OfferResponseStatus,
    /// 当前流程位置，从零开始，唯一的当前阶段定位依据。
    pub stage_position: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct CreateApplicationInput {
    pub id: ApplicationId,
    pub job_id: JobId,
    pub resume_id: ResumeId,
    pub session_id: SessionId,
}

/// 当前阶段已评估通过且存在下一阶段、等待候选人决定是否进入下一阶段的视图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingStageTransitionView {
    pub from_position: StagePosition,
    pub from_kind: StageKind,
    pub next_stage_position: StagePosition,
    pub next_stage_kind: StageKind,
    pub next_stage_title: String,
    pub score: u8,
    pub pass_score: u8,
    pub summary: String,
}

/// 面向 HTTP 与客户端的投递视图；阶段位置和类型来自岗位关联的流程模板。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationView {
    pub application: Application,
    pub company_id: CompanyId,
    pub job_title: String,
    pub resume_title: Option<String>,
    pub stages: Vec<ApplicationStageView>,
    pub latest_score: Option<u8>,
    pub pending_transition: Option<PendingStageTransitionView>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationStageView {
    pub position: StagePosition,
    pub kind: StageKind,
    pub title: String,
    pub pass_score: u8,
}

/// 面试编排所需的完整投递上下文（含公司/岗位简报与完整流水线定义）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationContext {
    pub view: ApplicationView,
    pub company_name: String,
    pub company_description: String,
    pub job_city: String,
    pub job_type: JobType,
    pub job_description: String,
    pub salary_min: Option<u32>,
    pub salary_max: Option<u32>,
    pub salary_months: Option<u8>,
    pub pipeline: PipelineDefinition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferView {
    pub application_id: ApplicationId,
    pub company_id: CompanyId,
    pub job_id: JobId,
    pub job_title: String,
    pub resume_id: ResumeId,
    pub resume_title: Option<String>,
    pub offer: crate::pipeline::model::OfferTerms,
    pub response_status: OfferResponseStatus,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplicationError {
    #[error("application not found")]
    NotFound,
    #[error("job is not available for application")]
    JobUnavailable,
    #[error("resume not found")]
    ResumeNotFound,
    #[error("session not found")]
    SessionNotFound,
    #[error("active application already exists for this job")]
    Conflict,
    #[error("invalid application state: {0}")]
    InvalidState(String),
    #[error("application store backend error: {message}")]
    Backend {
        message: String,
        #[source]
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
}
