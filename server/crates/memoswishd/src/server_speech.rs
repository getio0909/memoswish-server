//! 访客仅能读取可见快照生成过的发音。
use axum::{
    Json,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, Method, header},
    response::IntoResponse,
};
use memoswish_core::{
    CoreError, Principal,
    server_speech::{CONFIG_HEADER, SpeechCard, SpeechTarget, missing},
};
use std::net::SocketAddr;

use crate::{
    api::{ApiResult, Auth, bearer},
    app::AppState,
};

type WorkspacePath = (String, u32, String);
type PublishedPath = (String, u32, u32, String);

fn workspace((id, revision, block): WorkspacePath) -> SpeechTarget {
    SpeechTarget { card: SpeechCard::Workspace { id, revision }, block }
}

fn published((id, version, index, block): PublishedPath) -> SpeechTarget {
    SpeechTarget { card: SpeechCard::Published { id, version, index }, block }
}

async fn public_principal(
    st: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
    generate: bool,
) -> ApiResult<Option<Principal>> {
    let source = st.config.proxy_trust.source(Some(peer), headers)?;
    st.community_limiter.check(&source, 1.0).await?;
    if !generate && !headers.contains_key(header::AUTHORIZATION) {
        return Ok(None);
    }
    let token = bearer(headers).ok_or_else(|| CoreError::Unauthorized("workspace session required".into()))?;
    Ok(Some(st.services.auth.authenticate(Some(&token)).await?))
}

pub async fn workspace_track(
    State(st): State<AppState>,
    Auth(p): Auth,
    Path(path): Path<WorkspacePath>,
    headers: HeaderMap,
    method: Method,
) -> ApiResult<impl IntoResponse> {
    track(&st, Some(p), workspace(path), method == Method::POST, &headers).await
}

pub async fn public_track(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path(path): Path<PublishedPath>,
    method: Method,
) -> ApiResult<impl IntoResponse> {
    let generate = method == Method::POST;
    let p = public_principal(&st, peer, &headers, generate).await?;
    track(&st, p, published(path), generate, &headers).await
}

async fn track(
    st: &AppState,
    p: Option<Principal>,
    target: SpeechTarget,
    generate: bool,
    headers: &HeaderMap,
) -> ApiResult<impl IntoResponse + use<>> {
    let engine = st.pronunciation.as_ref().ok_or_else(missing)?;
    if headers.get(CONFIG_HEADER).is_some_and(|value| value.as_bytes() != engine.configuration_identity().as_bytes()) {
        return Err(CoreError::Conflict("server speech configuration changed".into()).into());
    }
    let payload = st
        .services
        .pronunciation_track(engine.clone(), p, target, generate, &st.config.community.operator_user_ids)
        .await?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(payload)))
}

pub async fn workspace_clip(
    State(st): State<AppState>,
    Auth(p): Auth,
    Path((id, revision, block, clip)): Path<(String, u32, String, String)>,
) -> ApiResult<impl IntoResponse> {
    audio(&st, Some(&p), workspace((id, revision, block)), &clip).await
}

pub async fn public_clip(
    State(st): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Path((id, version, index, block, clip)): Path<(String, u32, u32, String, String)>,
) -> ApiResult<impl IntoResponse> {
    let p = public_principal(&st, peer, &headers, false).await?;
    audio(&st, p.as_ref(), published((id, version, index, block)), &clip).await
}

async fn audio(
    st: &AppState,
    p: Option<&Principal>,
    target: SpeechTarget,
    clip: &str,
) -> ApiResult<impl IntoResponse + use<>> {
    let engine = st.pronunciation.as_ref().ok_or_else(missing)?;
    let payload = st.services.pronunciation_bytes(engine, p, target, clip).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "audio/wav"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        payload,
    ))
}
