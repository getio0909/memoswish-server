//! 社区 HTTP 入口。访客只读取公共快照，账户操作要求第一方凭据。
use crate::moderation::{block, blocked_authors, hidden_decks, hide, owner_card_reports, report};
use crate::{
    api::{ApiErr, ApiResult, Auth},
    app::AppState,
    web::{Language, Page},
};
use axum::{
    Json, Router,
    extract::{
        ConnectInfo, FromRequestParts, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
};
use memoswish_core::{AccountPrincipal, CoreError, community::CatalogViewer, repo::FeedLanguages};
use memoswish_protocol::*;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommunityConfig {
    pub enabled: bool,
    pub operator_user_ids: Vec<String>,
    pub seed_starters: bool,
    pub public_base_url: Option<String>,
}
impl CommunityConfig {
    pub(crate) fn routes_enabled(&self) -> bool {
        self.enabled
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if let Some(base) = &self.public_base_url {
            let url = url::Url::parse(base)?;
            anyhow::ensure!(
                url.scheme() == "https"
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "invalid community public base URL"
            );
        }
        Ok(())
    }
    fn confirmation(&self, mut preview: CommunityProposalPreview) -> CommunityProposalPreview {
        if let Some(base) = &self.public_base_url {
            preview.receipt.confirmation_url =
                format!("{}/community/confirm/{}", base.trim_end_matches('/'), preview.receipt.proposal_id);
        }
        preview
    }
}
pub(crate) fn limiter(
    cfg: &crate::Config,
) -> anyhow::Result<std::sync::Arc<dyn memoswish_core::rate_limit::RateLimiter>> {
    crate::admission::build(&cfg.admission, "community-feed", 60, 1.0, memoswish_core::rate_limit::FailureMode::Closed)
}
pub(crate) async fn initialize(state: &AppState) -> anyhow::Result<()> {
    if state.config.community.enabled && state.config.community.seed_starters {
        state.repo.seed_community().await?;
    }
    Ok(())
}
/// 参考条件：community.enabled 为 true。
pub fn router(cfg: &CommunityConfig) -> Router<AppState> {
    if !cfg.routes_enabled() {
        return Router::new();
    }
    Router::new()
        .route("/v1/community/feed", get(feed))
        .route("/v1/community/decks", get(decks))
        .route("/v1/community/decks/{id}", get(deck))
        .route("/v1/community/decks/{id}/versions/{version}/pronunciation/{clip}", get(public_pronunciation))
        .route(
            "/v1/community/decks/{id}/versions/{version}/cards/{index}/pronunciation/{block}",
            get(crate::server_speech::public_track).post(crate::server_speech::public_track),
        )
        .route(
            "/v1/community/decks/{id}/versions/{version}/cards/{index}/pronunciation/{block}/{clip}",
            get(crate::server_speech::public_clip),
        )
        .route("/v1/community/proposals", get(pending).post(propose))
        .route("/v1/community/proposals/{id}", get(proposal).delete(reject))
        .route("/v1/community/published", get(published))
        .route("/v1/community/approvals", post(approve))
        .route("/v1/community/unpublish", post(unpublish))
        .route("/v1/community/forks", post(fork))
        .route("/v1/community/forks/{id}", get(current_fork))
        .route("/v1/community/fork-updates", post(update_fork))
        .route("/v1/community/fork-diff", get(fork_diff))
        .route("/v1/community/fork-overlap", get(fork_overlap))
        .route("/v1/community/reports", post(report))
        .route("/v1/community/owner/card-reports", get(owner_card_reports))
        .route("/v1/community/hidden-deck", put(hide))
        .route("/v1/community/blocked-author", put(block))
        .route("/v1/community/hidden-decks", get(hidden_decks))
        .route("/v1/community/blocked-authors", get(blocked_authors))
        .route("/v1/community/subscription", put(subscribe))
        .route("/v1/community/subscriptions", get(subscriptions))
        .route("/v1/community/author-profile", get(profile).patch(set_profile))
        .route("/v1/me/feed-preferences", get(preferences).patch(set_preferences))
        .route("/c/{id}", get(share))
        .route("/community/confirm/{id}", get(confirm))
        .route("/community/confirm.js", get(confirm_script))
        .layer(axum::extract::DefaultBodyLimit::max(128 * 1024))
        .layer(axum::middleware::from_fn(no_store))
}

async fn no_store(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut res = next.run(req).await;
    res.headers_mut().insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    res
}
pub(crate) struct Account(pub(crate) AccountPrincipal);
impl FromRequestParts<AppState> for Account {
    type Rejection = ApiErr;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiErr> {
        let bearer = session_bearer(&parts.headers)?;
        Ok(Self(state.services.community_account(bearer).await?))
    }
}
fn session_bearer(headers: &HeaderMap) -> Result<&str, CoreError> {
    let (_, token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .ok_or_else(|| CoreError::Unauthorized("account session required".into()))?;
    Ok(token)
}
#[derive(Deserialize)]
pub(crate) struct IncomingFeedback {
    session_id: String,
    client_id: String,
    sent_at: chrono::DateTime<chrono::Utc>,
    events: Vec<IncomingEvent>,
}

#[derive(Deserialize)]
struct IncomingEvent {
    #[serde(default)]
    item_kind: Option<String>,
    #[serde(default, deserialize_with = "present")]
    public_deck_id: bool,
    #[serde(default, deserialize_with = "present")]
    public_version: bool,
    #[serde(default, deserialize_with = "present")]
    card_index: bool,
    #[serde(flatten)]
    learning: ImplicitFeedback,
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(d).map(|_| true)
}

impl IncomingFeedback {
    pub(crate) fn into_learning_batch(self) -> Result<(FeedbackBatch, Vec<RejectedEvent>), CoreError> {
        if self.events.len() > MAX_FEEDBACK_BATCH {
            return Err(CoreError::invalid(format!("at most {MAX_FEEDBACK_BATCH} events per batch")));
        }
        let mut events = Vec::new();
        let mut rejected = Vec::new();
        for e in self.events {
            if e.item_kind.as_deref() == Some("community_preview")
                || e.public_deck_id
                || e.public_version
                || e.card_index
            {
                rejected.push(RejectedEvent {
                    event_id: e.learning.event_id,
                    reason: "community previews do not accept feedback".into(),
                });
            } else {
                events.push(e.learning);
            }
        }
        Ok((
            FeedbackBatch { session_id: self.session_id, client_id: self.client_id, sent_at: self.sent_at, events },
            rejected,
        ))
    }
}

pub(crate) type Body<T> = Result<Json<T>, JsonRejection>;
pub(crate) fn body<T>(value: Body<T>) -> Result<T, CoreError> {
    value.map(|Json(v)| v).map_err(|_| CoreError::invalid("invalid community command"))
}
pub(crate) type Params<T> = Result<Query<T>, QueryRejection>;
pub(crate) fn query<T>(value: Params<T>) -> Result<T, CoreError> {
    value.map(|Query(v)| v).map_err(|_| CoreError::invalid("invalid community query"))
}
fn missing() -> CoreError {
    CoreError::NotFound("community item".into())
}
/// 缺省接受所有语言；显式排除的主要语言优先于通配符。
pub(crate) fn feed_languages(headers: &HeaderMap) -> FeedLanguages {
    let mut languages = FeedLanguages::default();
    if !headers.contains_key(header::ACCEPT_LANGUAGE) {
        languages.accepted.push("*".into());
    }
    for value in headers.get_all(header::ACCEPT_LANGUAGE).iter().filter_map(|v| v.to_str().ok()) {
        for range in value.split(',') {
            let mut parts = range.trim().split(';');
            let tag = parts.next().unwrap_or_default().trim();
            let mut weights = parts.filter_map(|p| {
                let (name, value) = p.trim().split_once('=')?;
                name.eq_ignore_ascii_case("q").then_some(value)
            });
            let Ok(q) = weights.next().unwrap_or("1").parse::<f32>() else { continue };
            if weights.next().is_some() || !(0.0..=1.0).contains(&q) {
                continue;
            }
            let primary = tag.split('-').next().unwrap_or_default();
            if tag != "*" && (!(1..=8).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic())) {
                continue;
            }
            let list = if q > 0.0 {
                if tag == "*" {
                    languages.accepted.clear();
                } else if languages.accepted.len() == 16 {
                    continue;
                }
                &mut languages.accepted
            } else if tag != "*" {
                &mut languages.excluded
            } else {
                continue;
            };
            let primary = primary.to_ascii_lowercase();
            if !list.contains(&primary) {
                if list.len() == 16 {
                    // 排除项超出预算时关闭本次目录匹配，避免截断后重新放行。
                    return Default::default();
                }
                list.push(primary);
            }
        }
    }
    languages
}

async fn feed(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    q: Params<AnonymousCommunityFeedQuery>,
) -> ApiResult<Json<AnonymousCommunityFeed>> {
    let source = s.config.proxy_trust.source(Some(peer), &h)?;
    s.community_limiter.check(&source, 1.0).await?;
    if h.contains_key(header::AUTHORIZATION) {
        return Err(CoreError::invalid("use the authenticated feed with credentials").into());
    }
    let q = query(q)?;
    Ok(Json(
        s.services
            .anonymous_community(q.cursor.as_deref(), q.limit.unwrap_or(20), q.preferred_community_language.as_deref())
            .await?,
    ))
}
async fn decks(
    State(s): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    q: Params<PublicCatalogQuery>,
) -> ApiResult<Json<PublicCatalogPage>> {
    // 旧目录浏览仍需登录。带查询的请求共用匿名刷流的来源预算。
    let has_session = headers.contains_key(header::AUTHORIZATION);
    let q = query(q)?;
    if q.q.is_some() {
        let source = s.config.proxy_trust.source(Some(peer), &headers)?;
        s.community_limiter.check(&source, 1.0).await?;
        let account =
            if has_session { Some(s.services.community_account(session_bearer(&headers)?).await?) } else { None };
        let viewer =
            account.as_ref().map_or(CatalogViewer::Anonymous, |a| CatalogViewer::Account { user_id: &a.user_id });
        Ok(Json(s.services.community().search(viewer, &q).await?))
    } else {
        let account = s.services.community_account(session_bearer(&headers)?).await?;
        Ok(Json(s.services.community().list(&account, &q).await?))
    }
}
async fn deck(
    State(s): State<AppState>,
    Account(a): Account,
    Path(id): Path<String>,
) -> ApiResult<Json<PublicDeckDetail>> {
    Ok(Json(
        s.services
            .community()
            .detail(CatalogViewer::Account { user_id: &a.user_id }, &id, None)
            .await?
            .ok_or_else(missing)?,
    ))
}
async fn public_pronunciation(
    State(s): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Path((id, version, clip)): Path<(String, u32, String)>,
) -> ApiResult<impl IntoResponse> {
    let source = s.config.proxy_trust.source(Some(peer), &headers)?;
    s.community_limiter.check(&source, 1.0).await?;
    let account = if headers.contains_key(header::AUTHORIZATION) {
        Some(s.services.community_account(session_bearer(&headers)?).await?)
    } else {
        None
    };
    let viewer = account.as_ref().map_or(CatalogViewer::Anonymous, |a| CatalogViewer::Account { user_id: &a.user_id });
    let object = tokio::time::timeout(
        memoswish_application::asset_delivery::DELIVERY_DEADLINE,
        s.services.read_public_pronunciation(viewer, &id, version, &clip),
    )
    .await
    .map_err(|_| CoreError::Unavailable("pronunciation delivery deadline exceeded".into()))??;
    Ok(([(header::CONTENT_TYPE, object.mime), (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into())], object.bytes))
}

async fn propose(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Body<CommunityProposalRequest>,
) -> ApiResult<impl IntoResponse> {
    let q = s
        .services
        .community()
        .propose(
            &p.tenant_id,
            &p,
            &body(q)?,
            s.config.community.public_base_url.as_deref(),
            s.services.quota.agent_proposals_per_15_minutes(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(s.config.community.confirmation(q))))
}
async fn pending(State(s): State<AppState>, Auth(p): Auth) -> ApiResult<Json<Vec<CommunityProposalPreview>>> {
    Ok(Json(
        s.services
            .community()
            .pending(&p.tenant_id, &p)
            .await?
            .into_iter()
            .map(|v| s.config.community.confirmation(v))
            .collect(),
    ))
}
async fn published(State(s): State<AppState>, Auth(p): Auth) -> ApiResult<Json<Vec<PublishedDeck>>> {
    Ok(Json(s.services.community().published(&p.tenant_id, &p).await?))
}
async fn proposal(
    State(s): State<AppState>,
    Account(a): Account,
    Path(id): Path<String>,
) -> ApiResult<Json<CommunityProposalPreview>> {
    Ok(Json(s.config.community.confirmation(s.services.community().proposal(&a, &id).await?.ok_or_else(missing)?)))
}
async fn reject(State(s): State<AppState>, Auth(p): Auth, Path(id): Path<String>) -> ApiResult<StatusCode> {
    s.services.community().reject(&p.tenant_id, &p, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn approve(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Body<CommunityApproval>,
) -> ApiResult<Json<PublicDeckDetail>> {
    Ok(Json(
        s.services
            .approve_community_with_recordings(&p, &body(q)?, s.config.community.public_base_url.as_deref())
            .await?,
    ))
}
async fn fork(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Body<CommunityFork>,
) -> ApiResult<Json<CommunityForkReceipt>> {
    let command = body(q)?;
    let limit = s.services.quota.card_write_limit(&p.tenant_id).await?;
    Ok(Json(
        s.services
            .fork_community_with_recordings(&p, &command, limit, s.config.community.public_base_url.as_deref())
            .await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CurrentForkQuery {
    deck_id: Option<String>,
}
async fn current_fork(
    State(s): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<String>,
    q: Params<CurrentForkQuery>,
) -> ApiResult<Json<Option<CommunityForkReceipt>>> {
    Ok(Json(s.services.community().current_fork(&p.tenant_id, &p, &id, query(q)?.deck_id.as_deref()).await?))
}
async fn fork_diff(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Params<CommunityForkDiffQuery>,
) -> ApiResult<Json<CommunityForkDiff>> {
    Ok(Json(
        s.services
            .community()
            .fork_diff(&p.tenant_id, &p, &query(q)?, s.config.community.public_base_url.as_deref())
            .await?,
    ))
}

async fn fork_overlap(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Params<CommunityFork>,
) -> ApiResult<Json<CommunityForkOverlap>> {
    Ok(Json(s.services.community().fork_overlap(&p.tenant_id, &p, &query(q)?).await?))
}

async fn update_fork(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Body<CommunityForkUpdate>,
) -> ApiResult<Json<CommunityForkUpdateReceipt>> {
    let command = body(q)?;
    let limit = s.services.quota.card_write_limit(&p.tenant_id).await?;
    Ok(Json(
        s.services
            .update_community_with_recordings(&p, &command, limit, s.config.community.public_base_url.as_deref())
            .await?,
    ))
}
async fn set_profile(
    State(s): State<AppState>,
    Auth(p): Auth,
    q: Body<CommunityAuthorProfileUpdate>,
) -> ApiResult<Json<CommunityAuthorProfile>> {
    Ok(Json(s.services.community().set_author_profile(&p.tenant_id, &p, &body(q)?).await?))
}
async fn unpublish(State(s): State<AppState>, Auth(p): Auth, q: Body<CommunityUnpublish>) -> ApiResult<StatusCode> {
    s.services.community().unpublish(&p.tenant_id, &p, &body(q)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn profile(State(s): State<AppState>, Auth(p): Auth) -> ApiResult<Json<CommunityAuthorProfile>> {
    Ok(Json(s.services.community().author_profile(&p.tenant_id, &p).await?))
}
async fn preferences(State(s): State<AppState>, Account(a): Account) -> ApiResult<Json<AccountFeedPreferences>> {
    Ok(Json(s.services.community().preferences(&a).await?))
}
async fn set_preferences(
    State(s): State<AppState>,
    Account(a): Account,
    q: Body<AccountFeedPreferenceUpdate>,
) -> ApiResult<Json<AccountFeedPreferences>> {
    Ok(Json(s.services.community().set_preferences(&a, &body(q)?).await?))
}
async fn subscribe(
    State(s): State<AppState>,
    Account(a): Account,
    q: Body<CommunitySubscription>,
) -> ApiResult<StatusCode> {
    s.services.community().subscribe(&a, &body(q)?).await?;
    Ok(StatusCode::NO_CONTENT)
}
async fn subscriptions(
    State(s): State<AppState>,
    Account(a): Account,
    q: Params<CommunityListQuery>,
) -> ApiResult<Json<CommunitySubscriptionsPage>> {
    Ok(Json(s.services.community().subscriptions(&a, &query(q)?).await?))
}
fn escape(v: &str) -> String {
    v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}
fn block_text(b: &PublicBlock) -> String {
    match b {
        PublicBlock::Text { text, .. } => text.clone(),
        PublicBlock::Quote { text, source, .. } => {
            [Some(text.as_str()), source.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("\n")
        }
        PublicBlock::Math { latex, .. } => latex.clone(),
        PublicBlock::Code { source, .. } => source.clone(),
        PublicBlock::List { items, .. } => items.join("\n"),
        PublicBlock::Table { header, rows } => {
            std::iter::once(header).chain(rows.iter()).map(|r| r.join(" | ")).collect::<Vec<_>>().join("\n")
        }
    }
}
fn face_text(face: &[PublicBlock]) -> String {
    face.iter().map(|block| escape(&block_text(block))).collect::<Vec<_>>().join("\n")
}
fn push_audio(html: &mut String, face: &[PublicBlock]) {
    for asset in face.iter().filter_map(PublicBlock::pronunciation_audio) {
        let url = escape(&format!("..{}", asset.url));
        html.push_str(&format!("<audio controls preload=\"none\" src=\"{url}\"></audio>"));
    }
}
async fn share(State(s): State<AppState>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult<impl IntoResponse> {
    let account = if headers.contains_key(header::AUTHORIZATION) {
        Some(s.services.community_account(session_bearer(&headers)?).await?)
    } else {
        None
    };
    let viewer = account.as_ref().map_or(CatalogViewer::Anonymous, |a| CatalogViewer::Account { user_id: &a.user_id });
    let d = s.services.community().detail(viewer, &id, None).await?.ok_or_else(missing)?;
    let snap = d.snapshot;
    let lang = Language::from_request(None, &headers);
    let mut cards = String::new();
    for card in &snap.cards {
        // 先看问题，点开再看答案。
        cards.push_str(&format!("<details><summary>{}</summary>", face_text(&card.front)));
        push_audio(&mut cards, &card.front);
        cards.push_str(&format!("<div class=\"answer\">{}</div>", face_text(&card.back)));
        push_audio(&mut cards, &card.back);
        cards.push_str("</details>");
    }
    let attr = &snap.attribution;
    let mut uri = url::Url::parse("com.memoswish.app:/community/deck").expect("static app URI");
    uri.query_pairs_mut().append_pair("public_deck_id", &id);
    if let Some(base) = &s.config.community.public_base_url {
        uri.query_pairs_mut().append_pair("base_url", base);
    }
    let title = escape(&snap.title);
    let description = escape(&snap.description);
    let about: String = [
        (lang.text("作者", "Author"), attr.author.pseudonym.clone()),
        (lang.text("版本", "Version"), d.public_version.to_string()),
        (lang.text("许可", "License"), "CC BY-SA 4.0".into()),
        (lang.text("致谢", "Credits"), attr.credits.clone()),
        (lang.text("来源", "Sources"), attr.sources.join(", ")),
        (lang.text("权利声明", "Rights"), attr.rights_statement.clone()),
        (lang.text("改动说明", "Changes"), attr.modification_note.clone()),
    ]
    .iter()
    .filter(|(_, value)| !value.trim().is_empty())
    .map(|(name, value)| format!("<dt>{name}</dt><dd>{}</dd>", escape(value)))
    .collect();
    let count = match lang {
        Language::Zh => format!("{} 张卡片 · {}", snap.cards.len(), escape(&attr.author.pseudonym)),
        Language::En => format!("{} cards · {}", snap.cards.len(), escape(&attr.author.pseudonym)),
    };
    let body = format!(
        "<h1 lang=\"{language}\">{title}</h1><p class=\"quiet\">{count}</p><p lang=\"{language}\">{description}</p><p><a class=\"button\" href=\"{open}\">{open_label}</a></p><p class=\"quiet\">{hint} <a href=\"{download}\">{download_label}</a></p><h2>{cards_label}</h2><div lang=\"{language}\">{cards}</div><h2>{about_label}</h2><dl>{about}</dl>",
        language = escape(&snap.language),
        open = escape(uri.as_str()),
        open_label = lang.text("在 App 中打开", "Open in the app"),
        hint =
            lang.text("把这组卡片加入你的学习。还没有 App？", "Add these cards to your study. Don’t have the app yet?"),
        download = escape(&crate::web::download_url()),
        download_label = lang.text("下载 Android App", "Download it for Android"),
        cards_label = lang.text("卡片（点开看答案）", "Cards (tap to see the answer)"),
        about_label = lang.text("关于这个卡组", "About this deck"),
    );
    let head = format!(
        "<meta name=\"description\" content=\"{description}\"><meta property=\"og:type\" content=\"website\"><meta property=\"og:site_name\" content=\"{}\"><meta property=\"og:title\" content=\"{title}\"><meta property=\"og:description\" content=\"{description}\">",
        escape(lang.brand())
    );
    let html = Page { lang, title: &snap.title, head: &head, nav: "", body: &body, wide: true }.render();
    Ok((
        [
            (header::CONTENT_SECURITY_POLICY, crate::web::SHARE_CSP),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::VARY, "Accept-Language"),
        ],
        Html(html),
    ))
}
async fn confirm() -> impl IntoResponse {
    let html = include_str!("community/confirm.html")
        .replace("<!--style-->", &format!("<style>{}</style>", crate::web::STYLE));
    ([(header::CONTENT_SECURITY_POLICY, crate::web::CONFIRM_CSP), (header::REFERRER_POLICY, "no-referrer")], Html(html))
}
async fn confirm_script() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("community/confirm.js"))
}
