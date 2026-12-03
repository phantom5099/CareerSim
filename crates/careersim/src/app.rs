//! 组合根：读配置、建连接池、装配适配器与路由，启动 HTTP 服务。

use std::sync::Arc;

use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;

use crate::{
    account::{password::Argon2idHasher, postgres_account_service},
    agent::{
        agent_loop::{AgentLoop, LoopConfig},
        context::DefaultContextBuilder,
        tool::ToolRegistry,
    },
    application::postgres_application_service,
    config::AppConfig,
    http::router::{AppState, router},
    interview::InterviewService,
    llm::openai_compat::OpenAiCompatibleClient,
    postgres_session_service,
    resume::{
        postgres_resume_service,
        storage::{AttachmentStore, LocalFsAttachmentStore, S3AttachmentStore},
    },
};

const MODEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// 启动服务；成功时阻塞到收到 Ctrl-C。
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = AppConfig::from_env()?;

    let pool = PgPoolOptions::new()
        .max_connections(config.db.max_connections)
        .acquire_timeout(config.db.acquire_timeout)
        .connect(&config.db.url)
        .await?;

    sqlx::migrate!("./migrations").run(&pool).await?;

    let http = reqwest::Client::builder().timeout(MODEL_TIMEOUT).build()?;
    let sessions = Arc::new(postgres_session_service(pool.clone()));

    let agent = Arc::new(AgentLoop::new(
        Arc::new(OpenAiCompatibleClient::new(config.llm, http)),
        Arc::new(DefaultContextBuilder),
        Arc::new(ToolRegistry::new()),
        sessions.clone(),
        LoopConfig {
            max_steps: config.max_steps,
        },
    ));

    let hasher = Argon2idHasher::with_params(
        config.argon2.m_cost_kib,
        config.argon2.t_cost,
        config.argon2.p_cost,
    )?;
    let account = postgres_account_service(pool.clone(), Arc::new(hasher));
    let attachment_store: Arc<dyn AttachmentStore> = match &config.storage {
        crate::config::AttachmentStorageConfig::LocalFs { dir } => {
            tracing::info!(dir = %dir, "attachment storage: local filesystem");
            Arc::new(LocalFsAttachmentStore::new(dir))
        }
        crate::config::AttachmentStorageConfig::S3 {
            endpoint,
            region,
            bucket,
            access_key_id,
            secret_access_key,
        } => {
            tracing::info!(endpoint = %endpoint, bucket = %bucket, "attachment storage: s3");
            Arc::new(S3AttachmentStore::new(
                endpoint,
                region,
                bucket.clone(),
                access_key_id,
                secret_access_key,
            ))
        }
    };
    let resume = Arc::new(postgres_resume_service(pool.clone(), attachment_store));
    let application = Arc::new(postgres_application_service(pool.clone()));
    let interview = Arc::new(InterviewService::new(
        application.clone(),
        resume.clone(),
        sessions.clone(),
        agent,
    ));

    // 公司模板目录（plan/01 §4.3）；PostgreSQL 适配。
    let catalog = crate::catalog::postgres_catalog_service(pool);

    let state = AppState {
        account: Arc::new(account),
        resume,
        catalog: Arc::new(catalog),
        application,
        interview,
        sessions,
        allowed_origins: config.http.allowed_origins.clone().into(),
        cookie_secure: config.http.cookie_secure,
    };
    let app = router(state);

    let listener = TcpListener::bind(&config.http.bind).await?;
    tracing::info!(bind = %config.http.bind, "http server listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

/// Ctrl-C 或 SIGTERM 后开始优雅停机。
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
    tracing::info!("shutdown signal received");
}
