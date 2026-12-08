//! 个人治理通过账户 HTTP 接口提供，实例操作使用离线数据库入口。
use crate::{
    Config,
    api::{ApiResult, Auth},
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
    s.services.submit_community_report(&a, &body(q)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
pub(crate) async fn owner_card_reports(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Params<CommunityListQuery>,
) -> ApiResult<Json<CommunityCardReportsPage>> {
    Ok(Json(s.services.community().owner_card_reports(&p.tenant_id, &p, &query(q)?).await?))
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
        #[arg(long)]
        group_cards: bool,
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
        Command::ListReports { after_id, limit, group_cards } => {
            let reports = repo.reports(&operator, after_id.as_deref(), limit).await?;
            if group_cards {
                println!("{}", serde_json::to_string(&group_reports(reports))?);
            } else {
                println!("{}", serde_json::to_string(&reports)?);
            }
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

fn group_reports(reports: Vec<memoswish_core::community::ModerationReport>) -> serde_json::Value {
    use std::collections::BTreeMap;
    let after_id = reports.last().map(|report| report.report_id.clone());
    let mut deck_reports = Vec::new();
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for report in reports {
        let command = &report.report;
        if let Some(card_id) = &command.card_id {
            let key = (command.public_deck_id.clone(), command.public_version, card_id.clone());
            groups.entry(key).or_default().push(report);
        } else {
            deck_reports.push(report);
        }
    }
    let card_groups: Vec<_> = groups
        .into_iter()
        .map(|((public_deck_id, public_version, card_id), mut reports)| {
            let snapshot = reports[0].card_snapshot.take();
            for report in &mut reports[1..] {
                report.card_snapshot = None;
            }
            serde_json::json!({
                "target": { "public_deck_id": public_deck_id, "public_version": public_version, "card_id": card_id },
                "snapshot": snapshot,
                "reports": reports,
            })
        })
        .collect();
    serde_json::json!({ "deck_reports": deck_reports, "card_groups": card_groups, "after_id": after_id })
}
