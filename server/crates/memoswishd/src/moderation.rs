//! 个人治理通过账户 HTTP 接口提供，实例操作使用离线数据库入口。
use crate::{
    Config,
    api::ApiResult,
    app::AppState,
    community::{Account, Body, Params, body, query},
};
use axum::{Json, extract::State, http::StatusCode};
use clap::{Args, Subcommand};
use memoswish_core::community::ModerationAction;
use memoswish_protocol::*;
use std::io::{IsTerminal, Read};

pub(crate) async fn report(
    State(s): State<AppState>,
    Account(a): Account,
    q: Body<CommunityReport>,
) -> ApiResult<StatusCode> {
    s.services.community().report(&a, &body(q)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
pub(crate) async fn hide(
    State(s): State<AppState>,
    Account(a): Account,
    q: Body<CommunityHide>,
) -> ApiResult<StatusCode> {
    s.services.community().hide(&a, &body(q)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
pub(crate) async fn block(
    State(s): State<AppState>,
    Account(a): Account,
    q: Body<CommunityBlock>,
) -> ApiResult<StatusCode> {
    s.services.community().block(&a, &body(q)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
pub(crate) async fn hidden_decks(
    State(s): State<AppState>,
    Account(a): Account,
    q: Params<CommunityListQuery>,
) -> ApiResult<Json<CommunityHiddenDecksPage>> {
    Ok(Json(s.services.community().hidden_decks(&a, &query(q)?).await?))
}
pub(crate) async fn blocked_authors(
    State(s): State<AppState>,
    Account(a): Account,
    q: Params<CommunityListQuery>,
) -> ApiResult<Json<CommunityBlockedAuthorsPage>> {
    Ok(Json(s.services.community().blocked_authors(&a, &query(q)?).await?))
}

#[derive(Args)]
pub struct Version {
    public_deck_id: String,
    version: u32,
    #[arg(long)]
    reason: String,
}

#[derive(Args)]
pub struct User {
    user_id: String,
    #[arg(long)]
    reason: String,
}

#[derive(Subcommand)]
pub enum Command {
    ListReports {
        #[arg(long)]
        after_id: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    Hide(Version),
    Restore(Version),
    Unpublish(Version),
    BanPublish(User),
    BanAccount(User),
    LiftBan(User),
}

pub async fn run(cfg: &Config, command: Command) -> anyhow::Result<()> {
    cfg.validate()?;
    anyhow::ensure!(
        cfg.community.enabled && !cfg.community.operator_user_ids.is_empty(),
        "community operators are not configured"
    );
    anyhow::ensure!(!std::io::stdin().is_terminal(), "operator session required on protected stdin");
    let mut bytes = Vec::new();
    std::io::stdin().take(256).read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() < 256, "invalid operator credential");
    let token = std::str::from_utf8(&bytes)
        .map_err(|_| anyhow::anyhow!("invalid operator credential"))?
        .trim_end_matches(['\r', '\n']);
    if cfg.profile == crate::deployment::Profile::Embedded {
        crate::directory_lock::acquire_existing(&cfg.data_dir)?;
    }
    let local = memoswish_storage::moderation::open_local(&cfg.database_url()).await?;
    let repo = local.repository();
    let operator = memoswish_application::moderation::operator(repo, token, &cfg.community.operator_user_ids).await?;
    let (action, reason) = match command {
        Command::ListReports { after_id, limit } => {
            let reports = repo.reports(&operator, after_id.as_deref(), limit).await?;
            println!("{}", serde_json::to_string(&reports)?);
            return Ok(());
        }
        Command::Hide(v) => {
            (ModerationAction::TakeDown { public_deck_id: v.public_deck_id, expected_version: v.version }, v.reason)
        }
        Command::Restore(v) => {
            (ModerationAction::Restore { public_deck_id: v.public_deck_id, expected_version: v.version }, v.reason)
        }
        Command::Unpublish(v) => {
            (ModerationAction::Unpublish { public_deck_id: v.public_deck_id, expected_version: v.version }, v.reason)
        }
        Command::BanPublish(u) => (ModerationAction::BanPublication { user_id: u.user_id }, u.reason),
        Command::BanAccount(u) => (ModerationAction::BanAccount { user_id: u.user_id }, u.reason),
        Command::LiftBan(u) => (ModerationAction::LiftBan { user_id: u.user_id }, u.reason),
    };
    repo.moderate(&operator, &action, &reason).await?;
    println!("Moderation action recorded");
    Ok(())
}
