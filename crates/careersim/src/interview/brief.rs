//! 将投递、简历、候选人资料和会话历史投影为 `TurnContext` 简报与 Offer 策略。

use std::fmt::Write as _;

use crate::{
    account::model::User,
    agent::{
        context::{
            CandidateBrief, CompanyBrief, JobBrief, PriorStageSummary, ResumeBrief, StageBrief,
        },
        session::{Session, SessionEventKind},
    },
    application::ApplicationContext,
    catalog::model::JobType,
    pipeline::model::{OfferPolicy, StagePosition},
    resume::{content::ResumeContent, model::Resume},
};

const DEFAULT_OFFER_DEADLINE_DAYS: u16 = 7;

pub(crate) fn build_stage_brief(
    app_ctx: &ApplicationContext,
    resume: Option<&Resume>,
    user: &User,
) -> StageBrief {
    StageBrief {
        company: CompanyBrief {
            name: app_ctx.company_name.clone(),
            description: app_ctx.company_description.clone(),
        },
        job: JobBrief {
            title: app_ctx.view.job_title.clone(),
            description: app_ctx.job_description.clone(),
        },
        resume: build_resume_brief(resume, user),
        candidate: build_candidate_brief(user),
    }
}

pub(crate) fn build_offer_policy(app_ctx: &ApplicationContext) -> OfferPolicy {
    let city = if app_ctx.job_city.trim().is_empty() {
        "面议".to_owned()
    } else {
        app_ctx.job_city.clone()
    };
    // 实习岗目录中的薪资区间多为日薪且无固定年薪月数，不能直接套用月薪+12..=24月策略。
    let (salary_min, salary_max, months) = match app_ctx.job_type {
        JobType::Internship => (None, None, None),
        JobType::Campus | JobType::Experienced => (
            app_ctx.salary_min,
            app_ctx.salary_max,
            app_ctx
                .salary_months
                .filter(|value| (12..=24).contains(value)),
        ),
    };
    OfferPolicy {
        city,
        salary_min,
        salary_max,
        months,
        deadline_days: DEFAULT_OFFER_DEADLINE_DAYS,
    }
}

pub(crate) fn extract_prior_summaries(
    session: &Session,
    current_position: StagePosition,
) -> Vec<PriorStageSummary> {
    session
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            SessionEventKind::StageCompleted {
                stage_position,
                stage_kind,
                evaluation,
                ..
            } if *stage_position < current_position => Some(PriorStageSummary {
                stage_position: *stage_position,
                stage_kind: *stage_kind,
                total: evaluation.total,
                passed: evaluation.passed,
                summary: evaluation.summary.clone(),
            }),
            _ => None,
        })
        .collect()
}

fn build_resume_brief(resume: Option<&Resume>, user: &User) -> ResumeBrief {
    let Some(resume) = resume else {
        return ResumeBrief {
            candidate_name: user.display_name.clone(),
            summary: "简历已被候选人删除，仅保留投递记录。".to_owned(),
        };
    };
    let candidate_name = if resume.content.name.trim().is_empty() {
        user.display_name.clone()
    } else {
        resume.content.name.trim().to_owned()
    };
    ResumeBrief {
        candidate_name,
        summary: format_resume_summary(&resume.content),
    }
}

fn format_resume_summary(content: &ResumeContent) -> String {
    let mut out = String::new();
    if !content.target_role.trim().is_empty() || !content.job_type.trim().is_empty() {
        let _ = writeln!(
            out,
            "求职意向：{} {}",
            content.job_type.trim(),
            content.target_role.trim()
        );
    }
    if !content.target_city.trim().is_empty() || !content.available_date.trim().is_empty() {
        let _ = writeln!(
            out,
            "意向城市：{} | 到岗时间：{}",
            content.target_city.trim(),
            content.available_date.trim()
        );
    }
    if !content.summary.trim().is_empty() {
        let _ = writeln!(out, "自我评价：{}", content.summary.trim());
    }
    if !content.educations.is_empty() {
        out.push_str("教育经历：\n");
        for edu in &content.educations {
            let _ = writeln!(
                out,
                "- {} {} {} ({}~{}) {}",
                edu.school.trim(),
                edu.degree.trim(),
                edu.major.trim(),
                edu.start_date.trim(),
                edu.end_date.trim(),
                edu.ranking.trim()
            );
        }
    }
    if !content.experiences.is_empty() {
        out.push_str("工作/实习经历：\n");
        for exp in &content.experiences {
            let _ = writeln!(
                out,
                "- {} · {} ({}, {}~{})：{}",
                exp.company.trim(),
                exp.role.trim(),
                exp.kind.trim(),
                exp.start_date.trim(),
                exp.end_date.trim(),
                exp.description.trim()
            );
        }
    }
    if !content.projects.is_empty() {
        out.push_str("项目经历：\n");
        for project in &content.projects {
            let _ = writeln!(
                out,
                "- {} · {} ({}~{})：{}",
                project.name.trim(),
                project.role.trim(),
                project.start_date.trim(),
                project.end_date.trim(),
                project.description.trim()
            );
        }
    }
    if !content.skills.is_empty() {
        let skills = content
            .skills
            .iter()
            .filter(|item| !item.name.trim().is_empty())
            .map(|item| {
                if item.level.trim().is_empty() {
                    item.name.trim().to_owned()
                } else {
                    format!("{}({})", item.name.trim(), item.level.trim())
                }
            })
            .collect::<Vec<_>>()
            .join("、");
        if !skills.is_empty() {
            let _ = writeln!(out, "技能：{skills}");
        }
    }
    if !content.honors.is_empty() {
        let honors = content
            .honors
            .iter()
            .filter(|item| !item.name.trim().is_empty())
            .map(|item| item.name.trim())
            .collect::<Vec<_>>()
            .join("、");
        if !honors.is_empty() {
            let _ = writeln!(out, "荣誉：{honors}");
        }
    }
    let trimmed = out.trim().to_owned();
    if trimmed.is_empty() {
        "候选人尚未填写详细简历内容。".to_owned()
    } else {
        trimmed
    }
}

fn build_candidate_brief(user: &User) -> CandidateBrief {
    let mut parts = Vec::new();
    if let Some(school) = &user.school
        && !school.trim().is_empty()
    {
        parts.push(format!("学校：{}", school.trim()));
    }
    if let Some(major) = &user.major
        && !major.trim().is_empty()
    {
        parts.push(format!("专业：{}", major.trim()));
    }
    if let Some(year) = user.graduation_year {
        parts.push(format!("毕业年份：{year}"));
    }
    if !user.target_roles.is_empty() {
        parts.push(format!("目标方向：{}", user.target_roles.join("、")));
    }
    if !user.target_cities.is_empty() {
        parts.push(format!("目标城市：{}", user.target_cities.join("、")));
    }
    CandidateBrief {
        background: if parts.is_empty() {
            format!("候选人：{}", user.display_name)
        } else {
            parts.join("；")
        },
    }
}
