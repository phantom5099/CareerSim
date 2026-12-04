//! 投递与面试路由测试：开场提问、模型打分、评估通过后的接受/拒绝门禁、未通过终态、Offer 签发与权限隔离。

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};

use crate::{
    agent::tool::ToolCall,
    llm::client::{ChatResponse, LlmError},
    testing::{ALLOWED_ORIGIN, app_with_llm_results, body_json, registered_cookie, send},
};

fn authed_json(method: &str, uri: &str, cookie: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(axum::http::header::ORIGIN, ALLOWED_ORIGIN)
        .header(axum::http::header::COOKIE, cookie)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn authed_empty(method: &str, uri: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(axum::http::header::ORIGIN, ALLOWED_ORIGIN)
        .header(axum::http::header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

fn text_reply(content: &str) -> Result<ChatResponse, LlmError> {
    Ok(ChatResponse {
        content: content.to_owned(),
        tool_calls: Vec::new(),
        usage: None,
    })
}

fn eval_reply(score: u8, summary: &str, offer: Option<Value>) -> Result<ChatResponse, LlmError> {
    let mut args = json!({
        "dimensions": [
            {"key": "match", "score": score, "note": "基于回答内容评分"}
        ],
        "summary": summary
    });
    if let Some(offer) = offer {
        args["offer"] = offer;
    }
    Ok(ChatResponse {
        content: String::new(),
        tool_calls: vec![ToolCall {
            call_id: "call_eval".to_owned(),
            name: "complete_stage".to_owned(),
            arguments: args.to_string(),
        }],
        usage: None,
    })
}

/// 准备一套完整投递前置资源（公司、项目、2 阶段流水线、岗位、简历），返回 `(cookie, application_id)`。
async fn setup_application(app: &Router, username: &str) -> (String, String) {
    let cookie = registered_cookie(app, username).await;

    let company = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/companies",
            &cookie,
            json!({
                "name": format!("{username}科技"),
                "industry": "人工智能",
                "city": "上海",
                "highlights": ["技术氛围好"],
            }),
        ),
    )
    .await;
    assert_eq!(company.status(), StatusCode::CREATED);
    let company_id = body_json(company).await["id"].as_str().unwrap().to_owned();

    let project = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/companies/{company_id}/projects"),
            &cookie,
            json!({ "name": "2027 校招", "season": "2027", "status": "open" }),
        ),
    )
    .await;
    assert_eq!(project.status(), StatusCode::CREATED);
    let project_id = body_json(project).await["id"].as_str().unwrap().to_owned();

    let rubric = json!({
        "passScore": 60,
        "dimensions": [
            {"key": "match", "label": "岗位匹配", "weight": 100, "criteria": "与岗位匹配度"}
        ]
    });
    let pipeline = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/projects/{project_id}/pipelines"),
            &cookie,
            json!({
                "name": "标准流程",
                "stages": [
                    {
                        "position": 0,
                        "kind": "tech_interview",
                        "title": "技术一面",
                        "minRounds": 1,
                        "maxRounds": 2,
                        "rubric": rubric
                    },
                    {
                        "position": 1,
                        "kind": "offer",
                        "title": "Offer 沟通",
                        "minRounds": 1,
                        "maxRounds": 2,
                        "rubric": rubric
                    }
                ]
            }),
        ),
    )
    .await;
    assert_eq!(pipeline.status(), StatusCode::CREATED);
    let pipeline_id = body_json(pipeline).await["id"].as_str().unwrap().to_owned();

    let job = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/projects/{project_id}/jobs"),
            &cookie,
            json!({
                "pipelineId": pipeline_id,
                "title": "后端工程师",
                "city": "上海",
                "jobType": "campus",
                "salaryMin": 18000,
                "salaryMax": 26000,
                "salaryMonths": 14,
                "status": "open"
            }),
        ),
    )
    .await;
    assert_eq!(job.status(), StatusCode::CREATED);
    let job_id = body_json(job).await["id"].as_str().unwrap().to_owned();

    let resume = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/resumes",
            &cookie,
            json!({
                "title": "后端简历",
                "payload": {
                    "name": "候选人",
                    "summary": "熟悉 Rust 与 PostgreSQL"
                }
            }),
        ),
    )
    .await;
    assert_eq!(resume.status(), StatusCode::CREATED);
    let resume_id = body_json(resume).await["id"].as_str().unwrap().to_owned();

    let application = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/applications",
            &cookie,
            json!({ "jobId": job_id, "resumeId": resume_id }),
        ),
    )
    .await;
    assert_eq!(application.status(), StatusCode::CREATED);
    let application_id = body_json(application).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    (cookie, application_id)
}

#[tokio::test]
async fn opening_score_pass_requires_accept_before_advancing() {
    let app = app_with_llm_results(vec![
        text_reply("你好，请先介绍你的后端项目经历。"),
        eval_reply(82, "经历扎实，建议进入下一阶段。", None),
    ]);
    let (cookie, app_id) = setup_application(&app, "alice").await;

    // 未完成评估直接调 /advance 必须被拒绝。
    let premature = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/advance"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(premature.status(), StatusCode::BAD_REQUEST);

    // 首次拉取会话：需要系统触发开场提问。
    let initial = send(
        app.clone(),
        authed_empty(
            "GET",
            &format!("/api/v1/applications/{app_id}/interview"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(initial.status(), StatusCode::OK);
    let initial_body = body_json(initial).await;
    assert_eq!(initial_body["needsOpening"], true);
    assert_eq!(initial_body["messages"].as_array().unwrap().len(), 0);

    // 触发开场提问：只暴露助手消息，隐藏系统引导消息，且 userRounds 仍为 0。
    let started = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/start"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(started.status(), StatusCode::OK);
    let started_body = body_json(started).await;
    assert_eq!(started_body["needsOpening"], false);
    assert_eq!(started_body["stage"]["userRounds"], 0);
    assert_eq!(started_body["messages"].as_array().unwrap().len(), 1);
    assert_eq!(started_body["messages"][0]["role"], "assistant");

    // 候选人作答后模型给出 82 分并通过：仍停留在第 0 阶段等待用户决定。
    let turn = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &cookie,
            json!({ "content": "我用 Rust 和 PostgreSQL 负责过高并发接口与事件日志系统。" }),
        ),
    )
    .await;
    assert_eq!(turn.status(), StatusCode::OK);
    let turn_body = body_json(turn).await;
    assert_eq!(turn_body["evaluation"]["total"], 82);
    assert_eq!(turn_body["evaluation"]["passed"], true);
    assert_eq!(turn_body["application"]["status"], "active");
    assert_eq!(turn_body["application"]["currentStagePosition"], 0);
    assert_eq!(turn_body["pendingTransition"]["nextStagePosition"], 1);
    assert_eq!(
        turn_body["pendingTransition"]["nextStageTitle"],
        "Offer 沟通"
    );

    // 待决策期间禁止继续提交回答。
    let extra_turn = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &cookie,
            json!({ "content": "我还想补充一点" }),
        ),
    )
    .await;
    assert_eq!(extra_turn.status(), StatusCode::BAD_REQUEST);

    // 接受进入下一阶段。
    let accepted = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/advance"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);
    let accepted_body = body_json(accepted).await;
    assert_eq!(accepted_body["status"], "active");
    assert_eq!(accepted_body["currentStage"], "offer");
    assert_eq!(accepted_body["currentStagePosition"], 1);
    assert!(accepted_body.get("pendingTransition").is_none());

    // 复盘第 0 阶段：保留评分与已接受决策。
    let review = send(
        app.clone(),
        authed_empty(
            "GET",
            &format!("/api/v1/applications/{app_id}/interview?position=0"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(review.status(), StatusCode::OK);
    let review_body = body_json(review).await;
    assert_eq!(review_body["isReview"], true);
    assert_eq!(review_body["decision"], "accepted");
    assert_eq!(review_body["evaluation"]["total"], 82);
}

#[tokio::test]
async fn declining_next_stage_marks_withdrawn_and_keeps_passed_stage_done() {
    let app = app_with_llm_results(vec![
        text_reply("请介绍一下你的核心项目。"),
        eval_reply(78, "表现良好，通过初筛。", None),
    ]);
    let (cookie, app_id) = setup_application(&app, "bob").await;

    send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/start"),
            &cookie,
        ),
    )
    .await;
    send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &cookie,
            json!({ "content": "我主导了核心服务重构。" }),
        ),
    )
    .await;

    let declined = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/decline"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(declined.status(), StatusCode::OK);
    let declined_body = body_json(declined).await;
    assert_eq!(declined_body["status"], "withdrawn");
    assert_eq!(declined_body["stages"][0]["state"], "done");
    assert!(declined_body.get("pendingTransition").is_none());

    // 拒绝后复盘记录显示 declined，且无法再推进。
    let review = send(
        app.clone(),
        authed_empty(
            "GET",
            &format!("/api/v1/applications/{app_id}/interview?position=0"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(body_json(review).await["decision"], "declined");

    let advance_after_decline = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/advance"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(advance_after_decline.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn failed_evaluation_marks_rejected_and_blocks_advance() {
    let app = app_with_llm_results(vec![
        text_reply("请谈谈你的技术栈。"),
        eval_reply(45, "与岗位核心要求差距较大。", None),
    ]);
    let (cookie, app_id) = setup_application(&app, "carol").await;

    send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/start"),
            &cookie,
        ),
    )
    .await;
    let turn = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &cookie,
            json!({ "content": "还没有相关后端经验。" }),
        ),
    )
    .await;
    assert_eq!(turn.status(), StatusCode::OK);
    let turn_body = body_json(turn).await;
    assert_eq!(turn_body["evaluation"]["passed"], false);
    assert_eq!(turn_body["application"]["status"], "rejected");
    assert_eq!(turn_body["application"]["stages"][0]["state"], "failed");
    assert!(turn_body.get("pendingTransition").is_none());

    let advance = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/advance"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(advance.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn offer_stage_pass_issues_offer_and_marks_last_stage_done() {
    let app = app_with_llm_results(vec![
        text_reply("请自我介绍。"),
        eval_reply(85, "初筛通过。", None),
        text_reply("恭喜进入 Offer 沟通，请说明你的期望薪资。"),
        eval_reply(
            88,
            "双方就薪资和入职时间达成一致。",
            Some(json!({
                "baseSalary": 22000,
                "months": 14,
                "bonus": "年终绩效 0-2 个月"
            })),
        ),
    ]);
    let (cookie, app_id) = setup_application(&app, "dave").await;

    // 通过第 0 阶段并接受进入 Offer 阶段。
    send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/start"),
            &cookie,
        ),
    )
    .await;
    send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &cookie,
            json!({ "content": "有三年 Rust 后端研发经历。" }),
        ),
    )
    .await;
    let accepted = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/advance"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);

    // 完成 Offer 阶段并签发 Offer。
    send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/start"),
            &cookie,
        ),
    )
    .await;
    let offer_turn = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &cookie,
            json!({ "content": "期望月薪 22k，14 薪，接受上海工作。" }),
        ),
    )
    .await;
    assert_eq!(offer_turn.status(), StatusCode::OK);
    let offer_body = body_json(offer_turn).await;
    assert_eq!(offer_body["application"]["status"], "offer");
    assert_eq!(offer_body["application"]["stages"][0]["state"], "done");
    assert_eq!(offer_body["application"]["stages"][1]["state"], "done");
    assert_eq!(offer_body["evaluation"]["offer"]["baseSalary"], 22000);
    assert_eq!(offer_body["evaluation"]["offer"]["months"], 14);
    assert_eq!(offer_body["evaluation"]["offer"]["city"], "上海");

    // Offer 列表可读到已签发条款。
    let offers = send(app.clone(), authed_empty("GET", "/api/v1/offers", &cookie)).await;
    assert_eq!(offers.status(), StatusCode::OK);
    let offers_body = body_json(offers).await;
    assert_eq!(offers_body.as_array().unwrap().len(), 1);
    assert_eq!(offers_body[0]["baseSalary"], 22000);
    assert_eq!(offers_body[0]["status"], "pending");

    // 离开 active 进入 offer（含 Offer 待答复）后允许重新投递；新在途投递建立后再次投递返回 409。
    let job_id = offer_body["application"]["jobId"]
        .as_str()
        .unwrap()
        .to_owned();
    let resume_id = offer_body["application"]["resumeId"]
        .as_str()
        .unwrap()
        .to_owned();
    let reapplied = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/applications",
            &cookie,
            json!({ "jobId": job_id, "resumeId": resume_id }),
        ),
    )
    .await;
    assert_eq!(reapplied.status(), StatusCode::CREATED);
    let reapplied_body = body_json(reapplied).await;
    assert_ne!(reapplied_body["id"], app_id);
    assert_eq!(reapplied_body["status"], "active");

    let duplicate_active = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/applications",
            &cookie,
            json!({ "jobId": job_id, "resumeId": resume_id }),
        ),
    )
    .await;
    assert_eq!(duplicate_active.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn interview_routes_enforce_input_bounds_ownership_and_upstream_errors() {
    let app = app_with_llm_results(vec![Err(LlmError::api("provider timeout"))]);
    let (alice_cookie, app_id) = setup_application(&app, "eve").await;
    let bob_cookie = registered_cookie(&app, "frank").await;

    // 空白回答被 400 拒绝。
    let blank = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &alice_cookie,
            json!({ "content": "   " }),
        ),
    )
    .await;
    assert_eq!(blank.status(), StatusCode::BAD_REQUEST);

    // 越权查看未到达的未来阶段被拒绝。
    let future = send(
        app.clone(),
        authed_empty(
            "GET",
            &format!("/api/v1/applications/{app_id}/interview?position=1"),
            &alice_cookie,
        ),
    )
    .await;
    assert_eq!(future.status(), StatusCode::BAD_REQUEST);

    // 其他用户访问返回 404，不泄露资源存在性。
    let other_user = send(
        app.clone(),
        authed_empty(
            "GET",
            &format!("/api/v1/applications/{app_id}/interview"),
            &bob_cookie,
        ),
    )
    .await;
    assert_eq!(other_user.status(), StatusCode::NOT_FOUND);

    // 模型上游报错映射为 502 upstream_error，不泄露底层错误正文。
    let upstream_fail = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/start"),
            &alice_cookie,
        ),
    )
    .await;
    assert_eq!(upstream_fail.status(), StatusCode::BAD_GATEWAY);
    let fail_body = body_json(upstream_fail).await;
    assert_eq!(fail_body["error"]["code"], "upstream_error");
    assert!(
        !fail_body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("provider timeout")
    );
}

#[tokio::test]
async fn resume_screening_evaluates_on_start_and_rejects_candidate_turns() {
    let app = app_with_llm_results(vec![
        eval_reply(84, "简历项目经历与岗位高度契合，通过书面初筛。", None),
        eval_reply(42, "缺少岗位要求的核心工程经历。", None),
    ]);
    let cookie = registered_cookie(&app, "grace").await;
    let second_cookie = registered_cookie(&app, "heidi").await;

    let company = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/companies",
            &cookie,
            json!({
                "name": "青梧测试数据",
                "industry": "数据服务",
                "city": "杭州",
                "size": "50–200 人",
                "tagline": "测试数据服务",
                "description": "用于初筛路由测试的虚构公司。",
                "logoText": "青",
                "accent": "#2F5D50"
            }),
        ),
    )
    .await;
    let company_id = body_json(company).await["id"].as_str().unwrap().to_owned();

    let project = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/companies/{company_id}/projects"),
            &cookie,
            json!({ "name": "2027 校招", "season": "2027", "status": "open" }),
        ),
    )
    .await;
    let project_id = body_json(project).await["id"].as_str().unwrap().to_owned();

    let rubric = json!({
        "passScore": 60,
        "dimensions": [
            {"key": "match", "label": "岗位匹配", "weight": 100, "criteria": "简历匹配度"}
        ]
    });
    let pipeline = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/projects/{project_id}/pipelines"),
            &cookie,
            json!({
                "name": "含初筛标准流程",
                "stages": [
                    {
                        "position": 0,
                        "kind": "hr_screen",
                        "title": "简历初筛",
                        "minRounds": 0,
                        "maxRounds": 0,
                        "rubric": rubric
                    },
                    {
                        "position": 1,
                        "kind": "tech_interview",
                        "title": "技术一面",
                        "minRounds": 1,
                        "maxRounds": 2,
                        "rubric": rubric
                    },
                    {
                        "position": 2,
                        "kind": "offer",
                        "title": "Offer",
                        "minRounds": 1,
                        "maxRounds": 2,
                        "rubric": rubric
                    }
                ]
            }),
        ),
    )
    .await;
    assert_eq!(pipeline.status(), StatusCode::CREATED);
    let pipeline_id = body_json(pipeline).await["id"].as_str().unwrap().to_owned();

    let job = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/projects/{project_id}/jobs"),
            &cookie,
            json!({
                "pipelineId": pipeline_id,
                "title": "数据工程实习生",
                "city": "杭州",
                "jobType": "internship",
                "status": "open"
            }),
        ),
    )
    .await;
    let job_id = body_json(job).await["id"].as_str().unwrap().to_owned();

    let resume = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/resumes",
            &cookie,
            json!({
                "title": "数据简历",
                "payload": {
                    "name": "测试候选人",
                    "summary": "熟悉 ETL 与 SQL 数据建模"
                }
            }),
        ),
    )
    .await;
    let resume_id = body_json(resume).await["id"].as_str().unwrap().to_owned();

    let created = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/applications",
            &cookie,
            json!({ "jobId": job_id, "resumeId": resume_id }),
        ),
    )
    .await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created_body = body_json(created).await;
    let app_id = created_body["id"].as_str().unwrap().to_owned();
    assert_eq!(created_body["currentStage"], "hr_screen");

    // 首次读取简历初筛：needsOpening 为 false，确保前端打开页面不会自动发问。
    let initial = send(
        app.clone(),
        authed_empty(
            "GET",
            &format!("/api/v1/applications/{app_id}/interview"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(initial.status(), StatusCode::OK);
    let initial_body = body_json(initial).await;
    assert_eq!(initial_body["needsOpening"], false);
    assert_eq!(initial_body["stage"]["minRounds"], 0);
    assert_eq!(initial_body["stage"]["maxRounds"], 0);
    assert_eq!(initial_body["messages"].as_array().unwrap().len(), 0);

    // 简历初筛严禁候选人提交回答。
    let turn_rejected = send(
        app.clone(),
        authed_json(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/turns"),
            &cookie,
            json!({ "content": "初筛不应允许作答" }),
        ),
    )
    .await;
    assert_eq!(turn_rejected.status(), StatusCode::BAD_REQUEST);

    // 用户点击开始评估：单次调用直接完成初筛评估并进入待决定态。
    let evaluated = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/interview/start"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(evaluated.status(), StatusCode::OK);
    let evaluated_body = body_json(evaluated).await;
    assert_eq!(evaluated_body["messages"].as_array().unwrap().len(), 0);
    assert_eq!(evaluated_body["evaluation"]["total"], 84);
    assert_eq!(evaluated_body["evaluation"]["passed"], true);
    assert_eq!(evaluated_body["application"]["status"], "active");
    assert_eq!(
        evaluated_body["pendingTransition"]["nextStageTitle"],
        "技术一面"
    );

    // 接受进入下一流程后，技术一面恢复 needsOpening = true 的对话模式。
    let accepted = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{app_id}/advance"),
            &cookie,
        ),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::OK);

    let next_room = send(
        app.clone(),
        authed_empty(
            "GET",
            &format!("/api/v1/applications/{app_id}/interview"),
            &cookie,
        ),
    )
    .await;
    let next_body = body_json(next_room).await;
    assert_eq!(next_body["stage"]["kind"], "tech_interview");
    assert_eq!(next_body["needsOpening"], true);

    // 另一名候选人初筛未达通过线时，直接置为 rejected 且当前阶段标记为 failed。
    let second_resume = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/resumes",
            &second_cookie,
            json!({
                "title": "基础简历",
                "payload": {
                    "name": "候选人乙",
                    "summary": "暂无相关方向经历"
                }
            }),
        ),
    )
    .await;
    let second_resume_id = body_json(second_resume).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let second_created = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/applications",
            &second_cookie,
            json!({ "jobId": job_id, "resumeId": second_resume_id }),
        ),
    )
    .await;
    let second_app_id = body_json(second_created).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let rejected = send(
        app.clone(),
        authed_empty(
            "POST",
            &format!("/api/v1/applications/{second_app_id}/interview/start"),
            &second_cookie,
        ),
    )
    .await;
    assert_eq!(rejected.status(), StatusCode::OK);
    let rejected_body = body_json(rejected).await;
    assert_eq!(rejected_body["evaluation"]["total"], 42);
    assert_eq!(rejected_body["evaluation"]["passed"], false);
    assert_eq!(rejected_body["application"]["status"], "rejected");
    assert_eq!(rejected_body["application"]["stages"][0]["state"], "failed");
    assert!(rejected_body.get("pendingTransition").is_none());

    // 初筛未通过进入 rejected 后，同一候选人可对该岗位重新发起投递。
    let second_reapplied = send(
        app.clone(),
        authed_json(
            "POST",
            "/api/v1/applications",
            &second_cookie,
            json!({ "jobId": job_id, "resumeId": second_resume_id }),
        ),
    )
    .await;
    assert_eq!(second_reapplied.status(), StatusCode::CREATED);
    let second_reapplied_body = body_json(second_reapplied).await;
    assert_ne!(second_reapplied_body["id"], second_app_id);
    assert_eq!(second_reapplied_body["status"], "active");
}
