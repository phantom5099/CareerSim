//! 面试阶段编排：连接投递上下文、简历简报、模型回合评估与候选人阶段推进决策。

pub mod brief;
pub mod model;
pub mod service;

pub use model::{
    DimensionEvaluationView, InterviewError, InterviewMessageRole, InterviewMessageView,
    InterviewStageView, InterviewView, StageDecisionKind, StageEvaluationView,
};
pub use service::InterviewService;
