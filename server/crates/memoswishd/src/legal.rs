//! 公共社区实例的双语条款、隐私告知、可接受使用政策与元数据页面；默认关闭，不影响自托管。

use axum::{
    Extension, Json, Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use memoswish_protocol::PrivacyPolicy;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::AppState;

/// 公共实例法律与隐私页面配置；默认关闭，不影响自托管部署。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LegalPagesConfig {
    /// 是否匿名提供内置双语条款、隐私告知、可接受使用政策及 JSON 元数据；启用时须使用多租户模式。
    pub enabled: bool,
    /// 实例对外 HTTPS 公共基址（支持反向代理子路径前缀，如 `https://community.example.com/memoswish`）。
    pub public_base_url: String,
    /// 可接受使用政策版本号（条款与隐私告知版本沿用 `privacy.terms_version` 与 `privacy.notice_version`）。
    pub acceptable_use_version: String,
    /// 当前政策生效日期（`YYYY-MM-DD`）。
    pub effective_date: String,
    /// 运营者名称（单维护者或运营主体，用于公开页面披露）。
    pub operator_name: String,
    /// 一般联系与隐私/数据权利请求渠道（邮箱或 HTTPS 联系页面）。
    pub operator_contact: String,
    /// 内容举报、版权投诉与处置申诉渠道（邮箱或 HTTPS 页面）。
    pub report_contact: String,
    /// 实例托管与运营所在地区说明（例如 `Germany (EU)`）。
    pub service_region: String,
    /// 计划停服或重大变更前的目标提前公告与导出窗口天数（启用时须为正整数）。
    pub shutdown_notice_days: u64,
    /// 分类保留期限配置（启用时各项须显式填写正整数）。
    pub retention: LegalRetentionConfig,
}

/// 运营者在公开页面披露的保留目标；此配置不调度清理。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LegalRetentionConfig {
    /// 备份快照的最长保留目标天数。
    pub backup_max_age_days: u64,
    /// 服务端与代理访问/运行日志的保留目标天数。
    pub access_log_days: u64,
    /// 过期会话与短期身份元数据的清理目标天数。
    pub expired_auth_metadata_days: u64,
    /// 删除请求后主数据与后台外部清理目标天数。
    pub erasure_target_days: u64,
}

impl LegalPagesConfig {
    /// 返回不含末尾斜杠的规范公共基址。
    pub fn normalized_base_url(&self) -> &str {
        self.public_base_url.trim_end_matches('/')
    }

    /// 返回公共基址中的反向代理子路径前缀（根部署为空字符串，子路径部署如 `/memoswish`）。
    pub fn base_path_prefix(&self) -> String {
        url::Url::parse(self.normalized_base_url())
            .ok()
            .map(|u| u.path().trim_end_matches('/').to_string())
            .unwrap_or_default()
    }

    /// 生成位于公共基址下的完整 HTTPS 页面地址。
    pub fn public_url(&self, route: &str) -> String {
        format!("{}/{}", self.normalized_base_url(), route.trim_start_matches('/'))
    }

    /// 生成位于公共基址路径前缀下的同源站内路径。
    pub fn public_path(&self, route: &str) -> String {
        format!("{}/{}", self.base_path_prefix(), route.trim_start_matches('/'))
    }

    /// 隐私告知页面的完整 HTTPS 地址。
    pub fn privacy_url(&self) -> String {
        self.public_url("/legal/privacy")
    }

    /// 服务条款页面的完整 HTTPS 地址。
    pub fn terms_url(&self) -> String {
        self.public_url("/legal/terms")
    }

    /// 可接受使用政策页面的完整 HTTPS 地址。
    pub fn acceptable_use_url(&self) -> String {
        self.public_url("/legal/acceptable-use")
    }

    /// 法律与隐私 JSON 元数据地址。
    pub fn metadata_url(&self) -> String {
        self.public_url("/legal/policy.json")
    }

    /// 当内置页面启用时，为省略的 `privacy.privacy_url` / `privacy.terms_url` 补齐同源子路径地址。
    pub fn effective_privacy_policy(&self, privacy: &PrivacyPolicy) -> PrivacyPolicy {
        let mut effective = privacy.clone();
        if self.enabled {
            if effective.privacy_url.is_empty() {
                effective.privacy_url = self.privacy_url();
            }
            if effective.terms_url.is_empty() {
                effective.terms_url = self.terms_url();
            }
        }
        effective
    }

    /// 脱敏副本：打印配置前隐藏非法基址和联系值。
    pub fn redacted(&self) -> Self {
        let mut copy = self.clone();
        if !copy.public_base_url.is_empty() && !is_valid_public_base_url(&copy.public_base_url) {
            copy.public_base_url = "***".into();
        }
        for contact in [&mut copy.operator_contact, &mut copy.report_contact] {
            if !contact.is_empty() && contact_kind(contact).is_none() {
                *contact = "***".into();
            }
        }
        copy
    }

    /// 校验内置法律页面配置；未启用时保持零约束，不影响自托管部署。
    pub fn validate(&self, privacy: &PrivacyPolicy) -> anyhow::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        anyhow::ensure!(
            is_valid_public_base_url(&self.public_base_url) && !has_template_placeholder(&self.public_base_url),
            "legal.public_base_url must be a canonical HTTPS URL (optional subpath prefix allowed) without credentials, query or fragment"
        );
        validate_text_field("privacy.notice_version", &privacy.notice_version, 128)?;
        validate_text_field("privacy.terms_version", &privacy.terms_version, 128)?;
        validate_text_field("legal.acceptable_use_version", &self.acceptable_use_version, 128)?;
        anyhow::ensure!(
            privacy.privacy_url.is_empty() || privacy.privacy_url == self.privacy_url(),
            "privacy.privacy_url must be empty or match legal.public_base_url + /legal/privacy when legal pages are enabled"
        );
        anyhow::ensure!(
            privacy.terms_url.is_empty() || privacy.terms_url == self.terms_url(),
            "privacy.terms_url must be empty or match legal.public_base_url + /legal/terms when legal pages are enabled"
        );
        anyhow::ensure!(
            self.effective_date.len() == 10
                && self.effective_date.is_ascii()
                && chrono::NaiveDate::parse_from_str(&self.effective_date, "%Y-%m-%d").is_ok(),
            "legal.effective_date must be a valid YYYY-MM-DD date"
        );
        validate_text_field("legal.operator_name", &self.operator_name, 128)?;
        validate_contact_field("legal.operator_contact", &self.operator_contact)?;
        validate_contact_field("legal.report_contact", &self.report_contact)?;
        validate_text_field("legal.service_region", &self.service_region, 128)?;
        anyhow::ensure!(
            (1..=365).contains(&self.shutdown_notice_days),
            "legal.shutdown_notice_days must be between 1 and 365"
        );
        anyhow::ensure!(
            (1..=3650).contains(&self.retention.backup_max_age_days),
            "legal.retention.backup_max_age_days must be between 1 and 3650"
        );
        anyhow::ensure!(
            (1..=3650).contains(&self.retention.access_log_days),
            "legal.retention.access_log_days must be between 1 and 3650"
        );
        anyhow::ensure!(
            (1..=365).contains(&self.retention.expired_auth_metadata_days),
            "legal.retention.expired_auth_metadata_days must be between 1 and 365"
        );
        anyhow::ensure!(
            (1..=365).contains(&self.retention.erasure_target_days),
            "legal.retention.erasure_target_days must be between 1 and 365"
        );
        Ok(())
    }
}

fn has_template_placeholder(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower.contains("{{")
        || lower.contains("}}")
        || ["replace-with", "replace-me", "change-me", "changeme", "todo"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

fn validate_text_field(field: &str, value: &str, max_len: usize) -> anyhow::Result<()> {
    anyhow::ensure!(
        !value.is_empty()
            && value.len() <= max_len
            && value.trim() == value
            && !value.chars().any(char::is_control)
            && !has_template_placeholder(value),
        "{field} must be a non-empty configured value without control characters or template placeholders"
    );
    Ok(())
}

fn is_valid_public_base_url(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 256
        || value.trim() != value
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return false;
    }
    let Ok(parsed) = url::Url::parse(value) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.host_str().is_some_and(|h| !h.is_empty())
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && !parsed.path().contains("//")
        && parsed.as_str().trim_end_matches('/') == value.trim_end_matches('/')
}

fn is_valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    value.len() <= 254
        && local.len() <= 64
        && local.split('.').all(|atom| {
            !atom.is_empty() && atom.bytes().all(|b| b.is_ascii_alphanumeric() || b"!$%&'*+-=^_`{|}~".contains(&b))
        })
        && domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn is_valid_https_contact(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once("://") else {
        return false;
    };
    let authority = rest.split_once('/').map_or(rest, |(authority, _)| authority);
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains('@')
        || value.contains('\\')
        || value.chars().any(char::is_whitespace)
        || value.chars().any(char::is_control)
    {
        return false;
    }
    url::Url::parse(value).is_ok_and(|u| {
        u.scheme() == "https"
            && u.host_str().is_some_and(|h| !h.is_empty())
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    })
}

enum ContactKind {
    Email,
    Https,
}

fn contact_kind(value: &str) -> Option<ContactKind> {
    if is_valid_email(value) {
        Some(ContactKind::Email)
    } else if is_valid_https_contact(value) {
        Some(ContactKind::Https)
    } else {
        None
    }
}

fn validate_contact_field(field: &str, value: &str) -> anyhow::Result<()> {
    validate_text_field(field, value, 256)?;
    anyhow::ensure!(
        contact_kind(value).is_some(),
        "{field} must be a valid email address or an HTTPS URL without credentials, query or fragment"
    );
    Ok(())
}

/// 匿名公开的条款、隐私告知、可接受使用政策、样式表及 JSON 元数据路由。
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/legal/terms", get(terms))
        .route("/legal/privacy", get(privacy))
        .route("/legal/acceptable-use", get(acceptable_use))
        .route("/legal/policy.json", get(policy_metadata))
        .route("/legal/style.css", get(style))
        .layer(middleware::from_fn(legal_headers))
}

const LEGAL_CSP: &str = "default-src 'none'; style-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

async fn legal_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    for (key, value) in [
        (header::CONTENT_SECURITY_POLICY, LEGAL_CSP),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        response.headers_mut().insert(key, HeaderValue::from_static(value));
    }
    response
}

/// 组装路由时由实际启用的社区服务提供；缺少扩展时只展示当前部署的通用政策。
#[derive(Clone, Copy, Default)]
pub(crate) struct CommunityNotices {
    pub catalog: bool,
    pub mcp_publication_approval: bool,
    pub moderation_audit: bool,
}

struct RuntimeFacts {
    registration_open: bool,
    password_reset_email_enabled: bool,
    external_ai_provider_configured: bool,
    external_ai_enabled: bool,
    external_tts_provider_configured: bool,
    external_tts_enabled: bool,
    diagnostic_forwarding_configured: bool,
    diagnostic_forwarding_enabled: bool,
    oidc_enabled: bool,
    mcp_http_enabled: bool,
    mcp_oauth_enabled: bool,
    community: CommunityNotices,
}

impl RuntimeFacts {
    fn from_state(st: &AppState, community: Option<Extension<CommunityNotices>>) -> Self {
        let mcp_http_enabled = st.config.mcp.http_enabled;
        #[cfg(feature = "mcp-oauth")]
        let mcp_oauth_enabled = mcp_http_enabled && st.oauth.is_some();
        #[cfg(not(feature = "mcp-oauth"))]
        let mcp_oauth_enabled = false;
        let mut community = community.map(|Extension(notices)| notices).unwrap_or_default();
        // 发布提案只能通过显式授予发布范围的 OAuth 客户端提交。
        community.mcp_publication_approval &= community.catalog && mcp_oauth_enabled;
        community.moderation_audit &= community.catalog;
        Self {
            registration_open: st.services.auth.registration_open(),
            password_reset_email_enabled: st.services.auth.password_email_enabled(),
            external_ai_provider_configured: st.services.content.explanation_config().external_provider_configured(),
            external_ai_enabled: st.services.external_explanation_enabled(),
            external_tts_provider_configured: st.services.media.external_speech_provider_configured(),
            external_tts_enabled: st.services.media.external_speech_enabled(),
            diagnostic_forwarding_configured: st.config.diagnostic_forwarding.enabled,
            diagnostic_forwarding_enabled: crate::diagnostics::forwarding_enabled(st),
            #[cfg(feature = "oidc")]
            oidc_enabled: st.oidc.is_some(),
            #[cfg(not(feature = "oidc"))]
            oidc_enabled: false,
            mcp_http_enabled,
            mcp_oauth_enabled,
            community,
        }
    }

    fn ai_disclosure(&self, policy: &PrivacyPolicy) -> (&'static str, &'static str) {
        external_processing(self.external_ai_provider_configured, self.external_ai_enabled, policy, "external_ai")
    }

    fn speech_disclosure(&self, policy: &PrivacyPolicy) -> (&'static str, &'static str) {
        external_processing(self.external_tts_provider_configured, self.external_tts_enabled, policy, "external_tts")
    }
}

async fn style(State(st): State<AppState>) -> Response {
    if !st.config.legal.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], include_str!("legal.css")).into_response()
}

async fn terms(State(st): State<AppState>, community: Option<Extension<CommunityNotices>>) -> Response {
    if !st.config.legal.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let policy = st.services.auth.privacy_policy();
    let facts = RuntimeFacts::from_state(&st, community);
    Html(render_terms(&st.config.legal, policy, &facts)).into_response()
}

async fn privacy(State(st): State<AppState>, community: Option<Extension<CommunityNotices>>) -> Response {
    if !st.config.legal.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let policy = st.services.auth.privacy_policy();
    let facts = RuntimeFacts::from_state(&st, community);
    Html(render_privacy(&st.config.legal, policy, &facts)).into_response()
}

async fn acceptable_use(State(st): State<AppState>, community: Option<Extension<CommunityNotices>>) -> Response {
    if !st.config.legal.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let facts = RuntimeFacts::from_state(&st, community);
    Html(render_acceptable_use(&st.config.legal, &facts)).into_response()
}

async fn policy_metadata(State(st): State<AppState>, community: Option<Extension<CommunityNotices>>) -> Response {
    if !st.config.legal.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }
    let legal = &st.config.legal;
    let policy = st.services.auth.privacy_policy();
    let facts = RuntimeFacts::from_state(&st, community);
    Json(json!({
        "enabled": true,
        "hosted": policy.hosted,
        "not_legal_advice": true,
        "public_base_url": legal.normalized_base_url(),
        "languages": ["en", "zh-CN"],
        "effective_date": legal.effective_date,
        "versions": {
            "terms": policy.terms_version,
            "privacy_notice": policy.notice_version,
            "acceptable_use": legal.acceptable_use_version
        },
        "urls": {
            "terms": legal.terms_url(),
            "privacy": legal.privacy_url(),
            "acceptable_use": legal.acceptable_use_url(),
            "privacy_policy_api": legal.public_url("/v1/privacy/policy"),
            "metadata": legal.metadata_url()
        },
        "operator": {
            "name": legal.operator_name,
            "contact": legal.operator_contact,
            "report_contact": legal.report_contact,
            "region": legal.service_region
        },
        "registration_open": facts.registration_open,
        "eligibility": policy.hosted.then(|| json!({
            "allowed_regions": policy.allowed_regions,
            "age_verification_method": "self_assertion"
        })),
        "retention": {
            "operator_target_fields": [
                "backup_max_age_days", "access_log_days", "expired_auth_metadata_days", "erasure_target_days"
            ],
            "backup_max_age_days": legal.retention.backup_max_age_days,
            "access_log_days": legal.retention.access_log_days,
            "expired_auth_metadata_days": legal.retention.expired_auth_metadata_days,
            "erasure_target_days": legal.retention.erasure_target_days,
            "feed_page_receipt_hours": 24,
            "learning_history": "retained_until_member_workspace_or_account_erasure"
        },
        "shutdown_notice_days": legal.shutdown_notice_days,
        "shutdown_notice_is_target": true,
        "service_facts": {
            "no_sla": true,
            "learning_history_public": false,
            "community_catalog_enabled": facts.community.catalog,
            "public_deck_license": facts.community.catalog.then_some("CC-BY-SA-4.0"),
            "mcp_publication_approval_enabled": facts.community.mcp_publication_approval,
            "moderation_audit_enabled": facts.community.moderation_audit,
            "source_code_license": "Apache-2.0",
            "password_reset_email_enabled": facts.password_reset_email_enabled,
            "external_ai_provider_configured": facts.external_ai_provider_configured,
            "external_ai_enabled": facts.external_ai_enabled,
            "external_tts_provider_configured": facts.external_tts_provider_configured,
            "external_tts_enabled": facts.external_tts_enabled,
            "diagnostic_forwarding_enabled": facts.diagnostic_forwarding_enabled,
            "oidc_enabled": facts.oidc_enabled,
            "mcp_http_enabled": facts.mcp_http_enabled,
            "mcp_oauth_enabled": facts.mcp_oauth_enabled
        },
        "purpose_versions": policy.purpose_versions
    }))
    .into_response()
}

pub(crate) fn escape_html(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn render_contact_link(contact: &str) -> String {
    let escaped = escape_html(contact);
    match contact_kind(contact) {
        Some(ContactKind::Email) => {
            let (local, domain) = contact.split_once('@').expect("validated contact email");
            let encoded: String = url::form_urlencoded::byte_serialize(local.as_bytes()).collect();
            format!("<a href=\"mailto:{encoded}@{domain}\">{escaped}</a>")
        }
        Some(ContactKind::Https) => format!("<a href=\"{escaped}\" rel=\"noopener noreferrer\">{escaped}</a>"),
        None => escaped,
    }
}

fn render_layout(
    cfg: &LegalPagesConfig,
    canonical_route: &str,
    en_title: &str,
    zh_title: &str,
    version: &str,
    body: &str,
) -> String {
    let brand_en = escape_html(env!("BRAND_EN_PRODUCT"));
    let brand_zh = escape_html(env!("BRAND_ZH_PRODUCT"));
    let canonical = escape_html(&cfg.public_url(canonical_route));
    let css_path = escape_html(&cfg.public_path("/legal/style.css"));
    let terms_path = escape_html(&cfg.public_path("/legal/terms"));
    let privacy_path = escape_html(&cfg.public_path("/legal/privacy"));
    let aup_path = escape_html(&cfg.public_path("/legal/acceptable-use"));
    let meta_path = escape_html(&cfg.public_path("/legal/policy.json"));
    let base_display = escape_html(cfg.normalized_base_url());
    let operator = escape_html(&cfg.operator_name);
    let region = escape_html(&cfg.service_region);
    let effective_date = escape_html(&cfg.effective_date);
    let version = escape_html(version);
    let contact = render_contact_link(&cfg.operator_contact);
    let report = render_contact_link(&cfg.report_contact);

    format!(
        "<!doctype html>\
<html lang=\"en\">\
<head>\
<meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{en_title} / {zh_title} — {brand_en}</title>\
<link rel=\"canonical\" href=\"{canonical}\">\
<link rel=\"stylesheet\" href=\"{css_path}\">\
</head>\
<body>\
<main>\
<header>\
<nav aria-label=\"Legal documents\">\
<a href=\"{terms_path}\">Terms of Use / 服务条款</a>\
<a href=\"{privacy_path}\">Privacy Notice / 隐私告知</a>\
<a href=\"{aup_path}\">Acceptable Use / 可接受使用政策</a>\
<a href=\"{meta_path}\">JSON Metadata / 元数据</a>\
<a href=\"#en\">English</a>\
<a href=\"#zh\">简体中文</a>\
</nav>\
<h1>{brand_en} ({brand_zh}) — {en_title} / {zh_title}</h1>\
<div class=\"notice\">\
<strong>Instance policies (not legal advice) / 实例政策（不构成法律意见）</strong>\
</div>\
<dl class=\"meta\">\
<dt>Instance / 实例地址</dt><dd><code>{base_display}</code></dd>\
<dt>API paths / API 路径</dt><dd>Append each API path to the instance URL above. 将文中的 API 路径接在上方实例地址之后。</dd>\
<dt>Version / 版本</dt><dd><code>{version}</code> (Effective / 生效日期: {effective_date})</dd>\
<dt>Operator / 运营者</dt><dd>{operator}</dd>\
<dt>Region / 运营地区</dt><dd>{region}</dd>\
<dt>Privacy &amp; General Contact / 隐私与一般联系</dt><dd>{contact}</dd>\
<dt>Reports &amp; Appeals / 举报与申诉</dt><dd>{report}</dd>\
</dl>\
</header>\
{body}\
<footer>\
<p>{brand_en} ({brand_zh}) software is licensed under Apache-2.0.</p>\
<p>{brand_en}（{brand_zh}）软件按 Apache-2.0 授权。</p>\
</footer>\
</main>\
</body>\
</html>"
    )
}

fn account_use(policy: &PrivacyPolicy) -> (String, String) {
    if policy.hosted {
        let regions = escape_html(&policy.allowed_regions.join(", "));
        return (
            format!(
                "For protected operations such as learning and editing, the server requires separate acknowledgement of the current Privacy Notice, acceptance of the current Terms, and a declaration that you are an adult in a supported region ({regions}). The server checks the declaration against the region list. It does not verify identity, age, or location independently."
            ),
            format!(
                "学习和编辑等受保护操作须分别确认当前《隐私告知》、接受当前《服务条款》，并自述您是来自受支持地区（{regions}）的成年人。服务端会将自述与地区名单核对，不独立核验身份、年龄或实际所在地。"
            ),
        );
    }
    (
        "This deployment does not apply the hosted adult and region declaration gate to routine signed-in use.".into(),
        "本部署的日常登录使用不设托管模式的成年及地区自述门槛。".into(),
    )
}

fn registration(facts: &RuntimeFacts) -> (&'static str, &'static str) {
    if facts.registration_open {
        ("Self-service registration is open.", "自助注册已开放。")
    } else {
        ("Self-service registration is closed.", "自助注册未开放。")
    }
}

fn mail_disclosure(facts: &RuntimeFacts) -> (&'static str, &'static str) {
    if facts.password_reset_email_enabled {
        (
            "The server uses configured SMTP for email verification and password reset codes.",
            "服务端使用已配置的 SMTP 发送邮箱验证和密码重置验证码。",
        )
    } else {
        (
            "The server sends no email verification or password-reset messages. An email-formatted password login ID alone does not prove mailbox ownership.",
            "服务端不发送邮箱验证或密码重置邮件。邮箱格式的密码登录 ID 本身不能证明邮箱归属。",
        )
    }
}

fn external_processing(
    configured: bool,
    enabled: bool,
    policy: &PrivacyPolicy,
    purpose: &str,
) -> (&'static str, &'static str) {
    let purpose_configured = memoswish_core::privacy::purpose_version(policy, purpose).is_some();
    match (configured, enabled, purpose_configured) {
        (false, _, _) => ("No external provider is configured for this function.", "此功能未配置外部服务。"),
        (_, true, _) => (
            "A provider is configured. Transfers are enabled for eligible requests and require current notice, terms, and adult-region decisions, plus a current, separate opt-in for this purpose. Use your first-party workspace session to read your choice with <code>GET /v1/privacy/state</code> or change or withdraw it with <code>POST /v1/privacy/state</code>.",
            "已配置外部服务，符合条件的请求可外发。外发须有当前有效的告知确认、条款接受、成年及地区自述，以及该用途的单独同意。使用第一方工作区会话，通过 <code>GET /v1/privacy/state</code> 查看选择，通过 <code>POST /v1/privacy/state</code> 修改或撤回。",
        ),
        (_, _, false) => (
            "A provider is configured. Transfers are blocked because the required privacy purpose is not configured.",
            "已配置外部服务，但因未配置此隐私用途，服务端拒绝外发。",
        ),
        (_, _, true) => (
            "A provider is configured. This server does not enable transfers for this function.",
            "已配置外部服务，此服务端未启用该功能的数据外发。",
        ),
    }
}

fn mcp_disclosure(facts: &RuntimeFacts) -> (&'static str, &'static str) {
    match (facts.mcp_http_enabled, facts.mcp_oauth_enabled) {
        (true, true) => ("HTTP MCP and its OAuth authorization are available.", "已启用 HTTP MCP 及其 OAuth 授权。"),
        (true, false) => ("HTTP MCP is available. MCP OAuth is disabled.", "已启用 HTTP MCP，MCP OAuth 未启用。"),
        (false, _) => ("HTTP MCP is disabled.", "HTTP MCP 未启用。"),
    }
}

const ACCESS_EN: &str = "Use your first-party account session to list access with <code>GET /v1/account/access/{kind}</code>, using <code>sessions</code>, <code>api-tokens</code>, or <code>grants</code> as the kind. To revoke an item, use its <code>id</code> and, for API tokens and OAuth grants, its <code>tenant_id</code> from the list. Use <code>DELETE /v1/account/access/sessions/{id}</code>, <code>DELETE /v1/account/access/api-tokens/{id}?tenant_id={tenant_id}</code>, or <code>DELETE /v1/account/access/grants/{id}?tenant_id={tenant_id}</code>.";
const ACCESS_ZH: &str = "使用第一方账户会话，通过 <code>GET /v1/account/access/{kind}</code> 查看访问清单。类别可选 <code>sessions</code>（会话）、<code>api-tokens</code>（API 令牌）或 <code>grants</code>（OAuth 授权）。撤销时使用清单中的 <code>id</code>，API 令牌和 OAuth 授权还须带上条目的 <code>tenant_id</code>。请求分别为 <code>DELETE /v1/account/access/sessions/{id}</code>、<code>DELETE /v1/account/access/api-tokens/{id}?tenant_id={tenant_id}</code> 或 <code>DELETE /v1/account/access/grants/{id}?tenant_id={tenant_id}</code>。";

const EXPORT_EN: &str = "Use a first-party account session to get your personal data and privacy records with <code>GET /v1/account/export/full</code>. This works even if you do not belong to any workspace. <code>GET /v1/workspace/export</code> is available to workspace roles with <code>AccountExport</code>, including Owners, Admins, Editors, and Learners. Draft rows are filtered by draft-read permission. Workspace assets are included separately, including assets used only in drafts.";
const EXPORT_ZH: &str = "使用第一方账户会话，通过 <code>GET /v1/account/export/full</code> 导出个人数据及隐私记录。没有工作区的账户也可使用此接口。拥有 <code>AccountExport</code> 权限的工作区角色（Owner、Admin、Editor、Learner）均可通过 <code>GET /v1/workspace/export</code> 导出。工作区导出按草稿读取权限过滤草稿记录，并另行包含工作区资产，含仅在草稿中使用的资产。";

const CLOSURE_EN: &str = "With a first-party workspace session, use <code>POST /v1/workspace/leave</code> to leave or <code>POST /v1/workspace/delete</code> to delete a workspace you own. Both requests require <code>confirmed_tenant_id</code> in the JSON body. To close your account, use a first-party account session with <code>POST /v1/account/close</code> and send <code>confirmed_user_id</code> and <code>confirmed_exclusive_workspaces</code> (the exact list of workspace IDs where you are the only member and Owner). If you are the sole Owner of a shared workspace, transfer ownership or delete the workspace before leaving it or closing your account. For an account with no workspaces, you can also use <code>DELETE /v1/account/empty</code> with your account session.";
const CLOSURE_ZH: &str = "使用第一方工作区会话，通过 <code>POST /v1/workspace/leave</code> 退出工作区，或通过 <code>POST /v1/workspace/delete</code> 删除您拥有的工作区。两个请求的 JSON 正文均须提供 <code>confirmed_tenant_id</code>。销户时，使用第一方账户会话请求 <code>POST /v1/account/close</code>，提交 <code>confirmed_user_id</code> 和 <code>confirmed_exclusive_workspaces</code>（您是唯一成员且为 Owner 的所有工作区 ID）。如果您是共享工作区的唯一 Owner，须先转让所有权或删除该工作区，再退出或销户。没有工作区时，也可使用账户会话请求 <code>DELETE /v1/account/empty</code>。";

const PUBLICATION_EN: &str = "For every public version, confirm that you have the rights to share all included material under CC BY-SA 4.0, provide attribution and sources, and give this instance permission to store, display, and distribute the snapshot.";
const PUBLICATION_ZH: &str = "每次发布公开版本均须确认您有权按 CC BY-SA 4.0 分享所含全部素材，注明署名和来源，并授权本实例存储、展示及分发该快照。";

const WITHDRAWAL_EN: &str = "Unpublishing or closing the author's account withdraws the snapshot from public distribution on this instance. Copies already lawfully obtained under CC BY-SA 4.0 may remain with their attribution and license.";
const WITHDRAWAL_ZH: &str =
    "撤展或作者销户会停止本实例公开分发该快照。此前按 CC BY-SA 4.0 合法取得的副本可保留，并须保留署名和许可。";

fn terms_catalog(community: CommunityNotices) -> (String, String) {
    if !community.catalog {
        return (
            format!(
                "<h3>Public community decks (CC BY-SA 4.0)</h3><p>Public publishing is closed. If it opens, these rules apply. {PUBLICATION_EN}</p>"
            ),
            format!(
                "<h3>社区公开卡组（CC BY-SA 4.0）</h3><p>公开发布尚未开放。开放后适用以下规则。{PUBLICATION_ZH}</p>"
            ),
        );
    }
    let (mcp_en, mcp_zh) = if community.mcp_publication_approval {
        (
            " An authorized MCP client can propose publication. The proposal requires your approval in the browser or App before the version goes public.",
            " 经授权的 MCP 客户端可以提出发布提案。公开该版本前，须由您本人在浏览器或 App 中批准。",
        )
    } else {
        ("", "")
    };
    (
        format!(
            "<h3>Public community decks (CC BY-SA 4.0)</h3><p>Anyone can read public previews without signing in. Workspace Owners and Admins can select already-published workspace cards, preview a versioned snapshot, and approve it for publication using a first-party session. Snapshots use sanitized card content and omit private media and embedded HTML.{mcp_en}</p><p>{PUBLICATION_EN} {WITHDRAWAL_EN}</p>"
        ),
        format!(
            "<h3>社区公开卡组（CC BY-SA 4.0）</h3><p>访客无需登录即可查看公开预览。工作区 Owner 和 Admin 可选取工作区内已发布的卡片，预览带版本的快照，再用第一方会话批准公开发布。公开快照使用经过清理的卡片内容，省略私有媒体与内嵌 HTML。{mcp_zh}</p><p>{PUBLICATION_ZH}{WITHDRAWAL_ZH}</p>"
        ),
    )
}

fn render_terms(cfg: &LegalPagesConfig, policy: &PrivacyPolicy, facts: &RuntimeFacts) -> String {
    let (account_en, account_zh) = account_use(policy);
    let (community_en, community_zh) = if policy.hosted {
        (
            concat!(
                " The official ",
                env!("BRAND_EN_PRODUCT"),
                " community instance is free to use and run by one maintainer."
            ),
            concat!(" ", env!("BRAND_ZH_PRODUCT"), " 官方社区实例免费开放，由一位维护者运营。"),
        )
    } else {
        ("", "")
    };
    let (signup_en, signup_zh) = registration(facts);
    let (mail_en, mail_zh) = mail_disclosure(facts);
    let (catalog_en, catalog_zh) = terms_catalog(facts.community);
    let (ai_en, ai_zh) = facts.ai_disclosure(policy);
    let (tts_en, tts_zh) = facts.speech_disclosure(policy);
    let (mcp_en, mcp_zh) = mcp_disclosure(facts);
    let shutdown_days = cfg.shutdown_notice_days;
    let privacy_path = escape_html(&cfg.public_path("/legal/privacy"));
    let aup_path = escape_html(&cfg.public_path("/legal/acceptable-use"));
    let report = render_contact_link(&cfg.report_contact);

    let body = format!(
        r#"<section id="en" lang="en">
<h2>English — Terms of Use</h2>
<h3>Service availability</h3>
<p>The service is provided on a best-effort basis with no uptime guarantee or service-level agreement. Capacity limits and rate limits may affect access.{community_en}</p>
<h3>Public pages and accounts</h3>
<p>These policies, server information, and privacy policy metadata are public. {signup_en} {account_en}</p>
<p>{mail_en} Keep your sign-in credentials secure.</p>
<h3>Private workspaces and learning</h3>
<p>Workspace decks and drafts are visible to members with the appropriate permissions. Learning history, review schedules, favourites, and behaviour signals are never public. See the <a href="{privacy_path}">Privacy Notice</a>.</p>
{catalog_en}
<h3>Delegated access, AI and speech</h3>
<p>{mcp_en} Use delegated clients only within the permissions you grant. They cannot opt you into optional data transfers. {ACCESS_EN}</p>
<ul><li>External AI. {ai_en}</li><li>External server-side speech. {tts_en}</li></ul>
<p>Generated study hints can contain mistakes. Verify important material.</p>
<h3>Acceptable use and reporting</h3>
<p>Follow the <a href="{aup_path}">Acceptable Use Policy</a>. Contact {report} to report abuse or copyright issues, or to appeal a decision.</p>
<h3>Data access and service changes</h3>
<p>{EXPORT_EN}</p><p>{CLOSURE_EN}</p>
<p>For planned shutdowns or major changes, the operator aims to give at least <strong>{shutdown_days} days</strong> of advance notice and keep export available during that window. Emergencies may require immediate action.</p>
</section>
<section id="zh" lang="zh-CN">
<h2>简体中文 — 服务条款</h2>
<h3>服务可用性</h3>
<p>本服务按尽力而为的原则提供，无可用性保证或服务等级协议。容量限制和速率限制可能影响访问。{community_zh}</p>
<h3>公开页面与账户</h3>
<p>本政策页面、服务端信息及隐私政策元数据可公开查看。{signup_zh}{account_zh}</p>
<p>{mail_zh}请妥善保管登录凭据。</p>
<h3>私有工作区与学习</h3>
<p>工作区卡组与草稿仅对拥有相应权限的成员可见。学习历史、复习排程、收藏及行为信号绝不公开。详见<a href="{privacy_path}">隐私告知</a>。</p>
{catalog_zh}
<h3>委托访问、AI 与语音</h3>
<p>{mcp_zh}请在授权范围内使用委托客户端。委托客户端不能代您同意可选数据外发。{ACCESS_ZH}</p>
<ul><li>外部 AI。{ai_zh}</li><li>服务端外部语音合成。{tts_zh}</li></ul>
<p>自动生成的学习提示可能有误，请核对重要内容。</p>
<h3>可接受使用与举报</h3>
<p>请遵守<a href="{aup_path}">可接受使用政策</a>。举报滥用或版权问题，或对处置提出申诉，请联系 {report}。</p>
<h3>数据访问与服务变更</h3>
<p>{EXPORT_ZH}</p><p>{CLOSURE_ZH}</p>
<p>计划停服或有重大变更时，运营者力争至少提前 <strong>{shutdown_days} 天</strong>公告，并在此期间保持导出可用。紧急情况可能需要立即处理。</p>
</section>"#
    );
    render_layout(cfg, "/legal/terms", "Terms of Use", "服务条款", &policy.terms_version, &body)
}

fn render_privacy(cfg: &LegalPagesConfig, policy: &PrivacyPolicy, facts: &RuntimeFacts) -> String {
    let (account_en, account_zh) = account_use(policy);
    let (learning_en, learning_zh) = if policy.hosted {
        (
            "Learning records are private. Workspace Owners and deck authors cannot export another learner’s records.",
            "学习记录为私有。工作区 Owner 和卡组作者无法导出其他学习者的记录。",
        )
    } else {
        (
            "Learning records are not public. On this deployment, workspace Owners with export permission can use <code>GET /v1/account/export</code> to obtain other members’ FSRS state, feedback events, feed sessions and delivery records, review preferences, and card controls. This applies even when the Owner is also a deck author.",
            "学习记录不公开。在本部署中，拥有导出权限的工作区 Owner 可通过 <code>GET /v1/account/export</code> 获取其他成员的 FSRS 状态、反馈事件、发卡会话及投递记录、复习偏好和卡片控制记录。Owner 同时是卡组作者时也有此权限。",
        )
    };
    let (signup_en, signup_zh) = registration(facts);
    let (ai_en, ai_zh) = facts.ai_disclosure(policy);
    let (tts_en, tts_zh) = facts.speech_disclosure(policy);
    let (diag_en, diag_zh) = external_processing(
        facts.diagnostic_forwarding_configured,
        facts.diagnostic_forwarding_enabled,
        policy,
        "diagnostics",
    );
    let (mcp_en, mcp_zh) = mcp_disclosure(facts);
    let (ai_data_en, ai_data_zh) = if facts.external_ai_enabled {
        (
            " An external explanation request can send selected card text to the provider.",
            "外部解析请求可能向服务提供者发送选定的卡片文本。",
        )
    } else {
        ("", "")
    };
    let (tts_data_en, tts_data_zh) = if facts.external_tts_enabled {
        (
            " An external speech request can send text to the configured speech engine.",
            "外部语音请求可能向配置的语音引擎发送文本。",
        )
    } else {
        ("", "")
    };
    let (diag_data_en, diag_data_zh) = if facts.diagnostic_forwarding_enabled {
        (" Forwarding sends structured diagnostic records.", "转发内容为结构化诊断记录。")
    } else {
        (
            " With forwarding off, the server stores submitted diagnostic reports locally for up to seven days.",
            "转发关闭时，已提交的诊断报告在服务端本地最多保存 7 天。",
        )
    };
    let (mail_en, mail_zh) = mail_disclosure(facts);
    let (oidc_en, oidc_zh) = if facts.oidc_enabled {
        (
            "When you use third-party sign-in, the server communicates with the configured identity provider.",
            "使用第三方登录时，服务端与配置的身份提供者通信。",
        )
    } else {
        ("Third-party OIDC sign-in is disabled.", "第三方 OIDC 登录已关闭。")
    };
    let (preview_en, preview_zh, snapshots_en, snapshots_zh, withdrawal_en, withdrawal_zh) = if facts.community.catalog
    {
        (
            " Public community previews also require no sign-in and do not create server-side learning records.",
            "查看公开社区预览同样无需登录，服务端不会生成学习记录。",
            "<tr><td>Public community snapshots</td><td>Published card content, pen name, opaque author ID per author and source workspace, tags, language, attribution, sources, rights statement, change notes, and CC BY-SA 4.0 license.</td><td>Public on this instance after publication.</td></tr>",
            "<tr><td>社区公开卡组快照</td><td>已公开发布的卡片内容、笔名、按作者及源工作区分配的不透明作者 ID、标签、语言、署名、来源、权利声明、修改说明及 CC BY-SA 4.0 许可。</td><td>发布后在本实例公开。</td></tr>",
            WITHDRAWAL_EN,
            WITHDRAWAL_ZH,
        )
    } else {
        ("", "", "", "", "", "")
    };
    let r = &cfg.retention;
    let shutdown_days = cfg.shutdown_notice_days;
    let contact = render_contact_link(&cfg.operator_contact);
    let report = render_contact_link(&cfg.report_contact);

    let body = format!(
        r#"<section id="en" lang="en">
<h2>English — Privacy Notice</h2>
<h3>Anonymous browsing and account use</h3>
<p>Reading these policy pages, <code>GET /v1/server-info</code>, and <code>GET /v1/privacy/policy</code> requires no account and creates no learning history.{preview_en} The server or proxy may process request IP addresses and paths for operations and abuse prevention.</p>
<p>{signup_en} {account_en}</p>
<h3>Data stored by this instance</h3>
<table>
<thead><tr><th>Category</th><th>What is stored</th><th>Visibility</th></tr></thead>
<tbody>
<tr><td>Account and access</td><td>Login ID, display name, password hash if applicable, workspace memberships and roles, session and API token hashes, grant metadata, and privacy decisions.</td><td>Private. Workspace membership and profile information is visible where permissions allow.</td></tr>
<tr><td>Workspace content</td><td>Decks, drafts and workspace-published revisions, correction reports, BGM bindings, and uploads and imported assets.</td><td>Available to workspace members with the appropriate permissions.</td></tr>
<tr><td>Learning and behaviour</td><td>Review history, FSRS state, review preferences, favourites, suspended or buried cards, feed receipts, compact delivery attribution, and signals such as dwell, flips, swipes, audio loops, and mute.</td><td>{learning_en}</td></tr>
{snapshots_en}
<tr><td>Operations and abuse prevention</td><td>Operational or access logs where enabled, rate limit counters, and minimal deletion markers to prevent late replay.</td><td>Restricted to operational and security use.</td></tr>
<tr><td>App storage</td><td>Session credentials in secure storage, caches scoped to your server, account, and workspace, pending sync, downloaded assets, and settings.</td><td>On your device. Server erasure does not erase exported files or device backups.</td></tr>
</tbody>
</table>
<h3>External services and delegated access</h3>
<ul>
<li><strong>External AI:</strong> {ai_en}{ai_data_en}</li>
<li><strong>External server-side speech:</strong> {tts_en}{tts_data_en}</li>
<li><strong>Diagnostic forwarding:</strong> {diag_en}{diag_data_en}</li>
<li><strong>Email:</strong> {mail_en}</li>
<li><strong>OIDC:</strong> {oidc_en}</li>
</ul>
<p>{mcp_en} Authorized tools receive data according to their granted workspace access and scopes. {ACCESS_EN}</p>
<h3>Retention, backups and deletion</h3>
<p>Feed sessions expire after <strong>24 hours</strong> of inactivity. Cleanup removes full page receipts after expiry. Compact delivery attribution and learning history are retained until the relevant member, workspace, or account is erased. Deleting an individual card does not erase past reviews.</p>
<p>The following periods are operator targets. The published settings do not schedule these tasks.</p>
<ul>
<li>Expired auth and session metadata: clean up within <strong>{auth_days} days</strong> of expiry. The operator must run and monitor cleanup.</li>
<li>Access and operational logs: retain for up to <strong>{log_days} days</strong>. The operator must rotate logs and remove expired copies.</li>
<li>Cold backups: retain for up to <strong>{backup_days} days</strong>. The operator must expire snapshots and external copies. Before reopening from a restored snapshot, the operator must isolate the restored instance, replay and verify recorded post-snapshot deletions, revocations, unlinks, and withdrawals, and keep it isolated if those records are incomplete.</li>
<li>Erasure: aim to complete server and background cleanup within <strong>{erasure_days} days</strong>. The operator must monitor pending cleanup. <code>204</code> means server-side cleanup is complete. <code>202</code> means durable cleanup is pending. Minimal deletion markers remain to prevent late replay.</li>
</ul>
<h3>Export, deletion and requests</h3>
<p>{EXPORT_EN} Workspace export reads rows and assets separately. It is not an atomic backup and it excludes passwords, token hashes, and unsynced device data.</p>
<p>{CLOSURE_EN} {withdrawal_en}</p>
<p>Contact {contact} for privacy requests and {report} for content reports and appeals. For a planned shutdown the operator aims for at least <strong>{shutdown_days} days</strong> of notice and export availability.</p>
</section>
<section id="zh" lang="zh-CN">
<h2>简体中文 — 隐私告知</h2>
<h3>匿名浏览与账户使用</h3>
<p>查阅政策页面、<code>GET /v1/server-info</code> 和 <code>GET /v1/privacy/policy</code> 无需账户，也不会产生学习记录。{preview_zh}服务端或反向代理可能出于运维和防滥用需要处理请求的 IP 地址和路径。</p>
<p>{signup_zh}{account_zh}</p>
<h3>本实例存储的数据</h3>
<table>
<thead><tr><th>类别</th><th>存储内容</th><th>可见范围</th></tr></thead>
<tbody>
<tr><td>账户与访问</td><td>登录 ID、显示名、密码哈希（如适用）、工作区成员及角色、会话和 API 令牌哈希、授权元数据及隐私决定。</td><td>私有。工作区成员身份及资料按权限显示。</td></tr>
<tr><td>工作区内容</td><td>卡组、草稿及工作区内已发布的修订、纠错报告、背景音乐绑定、上传及导入的资产。</td><td>仅拥有相应权限的工作区成员可访问。</td></tr>
<tr><td>学习与行为</td><td>复习历史、FSRS 状态、复习偏好、收藏、暂停或暂缓复习的卡片、发页回执、紧凑投递归因，以及停留、翻面、滑动、循环播放和静音等信号。</td><td>{learning_zh}</td></tr>
{snapshots_zh}
<tr><td>运维与防滥用</td><td>已启用的运行或访问日志、限流计数及防止晚到重放的最小删除标记。</td><td>仅用于运维和安全防护。</td></tr>
<tr><td>App 本机存储</td><td>存放在安全存储中的会话凭据、按服务端、账户和工作区隔离的缓存、待同步数据、下载资产及设置。</td><td>保存在您的设备上。服务端擦除不会清除已导出的文件或设备备份。</td></tr>
</tbody>
</table>
<h3>外部服务与委托访问</h3>
<ul>
<li><strong>外部 AI：</strong>{ai_zh}{ai_data_zh}</li>
<li><strong>服务端外部语音：</strong>{tts_zh}{tts_data_zh}</li>
<li><strong>诊断转发：</strong>{diag_zh}{diag_data_zh}</li>
<li><strong>邮件：</strong>{mail_zh}</li>
<li><strong>OIDC：</strong>{oidc_zh}</li>
</ul>
<p>{mcp_zh}获授权的工具可按其工作区权限和授权范围接收数据。{ACCESS_ZH}</p>
<h3>保留期限、备份与删除</h3>
<p>发卡会话在 <strong>24 小时</strong>无活动后失效，清理任务会在到期后移除完整发页回执。紧凑投递归因和学习历史保留至相关成员、工作区或账户擦除。单独删除一张卡不会清除历史复习记录。</p>
<p>以下期限为运营目标。公布这些设置不会调度清理任务。</p>
<ul>
<li>过期认证及会话元数据：目标是在到期后 <strong>{auth_days} 天</strong>内清理。运营者须运行并监控清理任务。</li>
<li>访问及运行日志：目标是最多保留 <strong>{log_days} 天</strong>。运营者须轮转日志并删除到期副本。</li>
<li>冷备份：目标是最多保留 <strong>{backup_days} 天</strong>。运营者须清除到期快照和外部副本。快照恢复后，须先隔离实例，重放并验证快照之后的删除、撤权、解绑和撤回记录，再恢复对外服务。记录不全时须保持隔离。</li>
<li>擦除：目标是在 <strong>{erasure_days} 天</strong>内完成服务端和后台清理。运营者须跟踪待办清理。<code>204</code> 表示服务端清理已完成，<code>202</code> 表示仍有持久化的清理任务待处理。最小删除标记保留以防晚到重放。</li>
</ul>
<h3>导出、删除与隐私请求</h3>
<p>{EXPORT_ZH}工作区导出分别读取记录和资产，并非原子备份，不含密码、令牌哈希或设备上尚未同步的数据。</p>
<p>{CLOSURE_ZH}{withdrawal_zh}</p>
<p>隐私请求请联系 {contact}，内容举报与申诉请联系 {report}。计划停服时，运营者力争至少提前 <strong>{shutdown_days} 天</strong>公告，并在此期间保持导出可用。</p>
</section>"#,
        auth_days = r.expired_auth_metadata_days,
        log_days = r.access_log_days,
        backup_days = r.backup_max_age_days,
        erasure_days = r.erasure_target_days,
    );
    render_layout(cfg, "/legal/privacy", "Privacy Notice", "隐私告知", &policy.notice_version, &body)
}

fn render_acceptable_use(cfg: &LegalPagesConfig, facts: &RuntimeFacts) -> String {
    let community = facts.community;
    let (mcp_en, mcp_zh) = mcp_disclosure(facts);
    let terms_path = escape_html(&cfg.public_path("/legal/terms"));
    let privacy_path = escape_html(&cfg.public_path("/legal/privacy"));
    let report = render_contact_link(&cfg.report_contact);
    let (publish_en, publish_zh, report_en, report_zh) = if community.catalog {
        (
            format!(
                "<h3>Public publishing (CC BY-SA 4.0)</h3><p>Share only original or properly licensed community decks. {PUBLICATION_EN} This also applies to imports and agent-assisted material. Keep material with unclear rights or provenance private.</p>"
            ),
            format!(
                "<h3>公开发布（CC BY-SA 4.0）</h3><p>仅可公开分享原创或合法授权的社区卡组。{PUBLICATION_ZH}导入及代理辅助生成的素材也适用此规则。权利或来源不清的素材须留在私有工作区。</p>"
            ),
            " For public decks, include the deck ID and version.",
            "涉及公开卡组时，请附卡组 ID 和版本。",
        )
    } else {
        (
            format!(
                "<h3>Public publishing (CC BY-SA 4.0)</h3><p>If public publishing opens, share only original or properly licensed community decks. {PUBLICATION_EN} This also applies to imports and agent-assisted material. Keep material with unclear rights or provenance private.</p>"
            ),
            format!(
                "<h3>公开发布（CC BY-SA 4.0）</h3><p>公开发布开放后，仅可公开分享原创或合法授权的社区卡组。{PUBLICATION_ZH}导入及代理辅助生成的素材也适用此规则。权利或来源不清的素材须留在私有工作区。</p>"
            ),
            "",
            "",
        )
    };
    let (audit_en, audit_zh) = if community.moderation_audit {
        (
            " The community moderation tools record operator actions in an audit log.",
            "社区治理工具会将运营者的处置动作写入审计记录。",
        )
    } else {
        ("", "")
    };

    let body = format!(
        r#"<section id="en" lang="en">
<h2>English — Acceptable Use Policy</h2>
<h3>Permitted use</h3>
<p>Create, import, and review cards in workspaces you are authorized to use. {mcp_en} Use delegated clients within their granted permissions and service limits.</p>
<h3>Prohibited content and behaviour</h3>
<ul>
<li>Do not share copyrighted textbooks, courses, exam banks, or scraped decks without permission or remove required attribution or license notices.</li>
<li>Do not upload illegal material, child sexual abuse material, malware, phishing, threats, hate speech, harassment, or personal or sensitive data of others without their consent.</li>
<li>Do not spam, automate bulk sign-ups, exceed rate limits or quotas, disrupt the service, probe it without authorization, or use it for general file hosting.</li>
<li>Do not impersonate another author or inject scripts, hidden links, or tracking content.</li>
</ul>
{publish_en}
<h3>Reporting and appeals</h3>
<p>Contact {report} with the reason and supporting information for abuse reports or copyright complaints.{report_en} The operator may remove content or limit access in response to policy violations or to protect the service.{audit_en}</p>
<p>Contact {report} to appeal a decision. If access restrictions prevent you from exporting data or closing your account, contact the operator through the <a href="{privacy_path}">Privacy Notice</a>. See also the <a href="{terms_path}">Terms of Use</a>.</p>
</section>
<section id="zh" lang="zh-CN">
<h2>简体中文 — 可接受使用政策</h2>
<h3>允许的用途</h3>
<p>在获得授权的工作区创作、导入和复习卡片。{mcp_zh}使用委托客户端时须遵守授权范围和服务限制。</p>
<h3>禁止的内容与行为</h3>
<ul>
<li>不得擅自分享受版权保护的教材、课程、题库或抓取的卡组，不得移除必要的署名或许可声明。</li>
<li>不得上传违法材料、儿童性虐待材料、恶意软件、钓鱼内容、威胁、仇恨言论、骚扰内容或未经同意的他人个人或敏感数据。</li>
<li>不得发送垃圾信息、批量自动注册、绕过限流或配额、干扰服务、未经授权探测服务，或将本实例用作通用文件托管。</li>
<li>不得冒充其他作者，也不得注入脚本、隐藏链接或追踪内容。</li>
</ul>
{publish_zh}
<h3>举报与申诉</h3>
<p>举报滥用或投诉侵权，请联系 {report}，并附理由及佐证材料。{report_zh}运营者可移除违规内容或限制访问，以处理违规行为或保障服务运行。{audit_zh}</p>
<p>如对处置有异议，请联系 {report} 申诉。如访问受限导致无法导出数据或销户，请通过<a href="{privacy_path}">隐私告知</a>联系运营者。另见<a href="{terms_path}">服务条款</a>。</p>
</section>"#
    );
    render_layout(
        cfg,
        "/legal/acceptable-use",
        "Acceptable Use Policy",
        "可接受使用政策",
        &cfg.acceptable_use_version,
        &body,
    )
}
