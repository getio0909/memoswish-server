//! 浏览器开户复用密码入口的准入及账户事务。
use crate::{app::AppState, legal::escape_html as escape};
use axum::{
    Form, Router,
    extract::{RawQuery, Request, State, rejection::FormRejection},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use memoswish_core::CoreError;
use memoswish_protocol::{RegisterRequest, RegistrationConsent};
use serde::Deserialize;
use url::{Url, form_urlencoded};

const COOKIE: &str = "__Host-lt-signup";

pub(crate) fn router() -> Router<AppState> {
    Router::new().route("/signup", get(show).post(submit)).layer(middleware::from_fn(headers))
}

async fn headers(req: Request, next: Next) -> Response {
    with_headers(next.run(req).await)
}

pub(crate) fn with_headers(mut response: Response) -> Response {
    crate::admin::secure_headers(&mut response, false);
    response.headers_mut().append(header::VARY, "Accept-Language".parse().expect("static header"));
    response
}

#[derive(Clone, Copy)]
pub(crate) enum Language {
    Zh,
    En,
}

impl Language {
    pub(crate) fn from_request(query: Option<&str>, headers: &HeaderMap) -> Self {
        let selection = form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .find_map(|(name, value)| (name == "lang").then_some(value));
        match selection.as_deref() {
            Some("en") => return Self::En,
            Some("zh") => return Self::Zh,
            _ => {}
        }
        headers
            .get_all(header::ACCEPT_LANGUAGE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .filter_map(|item| {
                let (tag, params) = item.trim().split_once(';').unwrap_or((item.trim(), ""));
                let quality =
                    if params.is_empty() { 1.0 } else { params.trim().strip_prefix("q=")?.parse::<f32>().ok()? };
                let lang = match tag.split('-').next()?.to_ascii_lowercase().as_str() {
                    "zh" => Self::Zh,
                    "en" => Self::En,
                    _ => return None,
                };
                (quality > 0.0 && quality <= 1.0).then_some((lang, quality))
            })
            .fold((Self::Zh, 0.0), |best, item| if item.1 > best.1 { item } else { best })
            .0
    }

    fn text<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }

    fn path(self, oauth: &str) -> String {
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("lang", self.text("zh", "en"));
        if !oauth.is_empty() {
            query.append_pair("oauth", oauth);
        }
        escape(&format!("signup?{}", query.finish()))
    }
}

fn page(lang: Language, oauth: &str, status: StatusCode, title: &str, body: String) -> Response {
    let zh = Language::Zh.path(oauth);
    let en = Language::En.path(oauth);
    let language = lang.text("zh-CN", "en");
    let title = escape(title);
    let brand = escape(lang.text(env!("BRAND_ZH_PRODUCT"), env!("BRAND_EN_PRODUCT")));
    (
        status,
        Html(format!(
            r#"<!doctype html><html lang="{language}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} · {brand}</title></head><body><nav><a href="{zh}" lang="zh-CN">简体中文</a> · <a href="{en}" lang="en">English</a></nav><main><h1>{title}</h1>{body}</main></body></html>"#
        )),
    )
        .into_response()
}

fn message(lang: Language, status: StatusCode, title: &str, detail: &str) -> Response {
    page(lang, "", status, title, format!("<p role=\"alert\">{}</p>", escape(detail)))
}

pub(crate) fn admission_error(lang: Language, error: &CoreError) -> Response {
    let status = StatusCode::from_u16(error.http_status()).expect("HTTP error");
    let detail = match error {
        CoreError::QuotaExceeded(_) => lang.text("请求过于频繁，请稍后重试。", "Too many requests. Try again later."),
        CoreError::Unavailable(_) | CoreError::Internal(_) => {
            lang.text("服务暂时不可用，请稍后重试。", "The service is temporarily unavailable. Try again later.")
        }
        _ => lang.text("请检查表单内容后重试。", "Check your form and try again."),
    };
    let mut response = message(lang, status, lang.text("无法提交注册", "Could not submit registration"), detail);
    crate::admin::secure_headers(&mut response, false);
    response
}

pub(crate) fn closed(lang: Language) -> Response {
    message(
        lang,
        StatusCode::FORBIDDEN,
        lang.text("注册暂未开放", "Registration is closed"),
        lang.text(
            "当前无法创建新账户。已有账户仍可登录。",
            "New accounts are unavailable. Existing users can still sign in.",
        ),
    )
}

fn csrf_cookie(headers: &HeaderMap) -> Option<&str> {
    let mut cookies = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .filter_map(|(name, value)| (name == COOKIE).then_some(value));
    let value = cookies.next()?;
    (cookies.next().is_none()
        && value.len() == 43
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    .then_some(value)
}

fn oauth_id(value: &str) -> &str {
    if value
        .strip_prefix("lto_req_")
        .is_some_and(|id| id.len() == 43 && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')))
    {
        value
    } else {
        ""
    }
}

fn legal_link(label: &str, configured: &str, builtin: Option<&str>, version: &str) -> String {
    let url = builtin.or_else(|| {
        Url::parse(configured)
            .ok()
            .filter(|u| {
                u.scheme() == "https" && u.host().is_some() && u.username().is_empty() && u.password().is_none()
            })
            .map(|_| configured)
    });
    let label = escape(label);
    let version = if version.is_empty() { String::new() } else { format!(" ({})", escape(version)) };
    match url {
        Some(url) => format!("<a href=\"{}\">{label}</a>{version}", escape(url)),
        None => format!("{label}{version}"),
    }
}

fn form_page(st: &AppState, lang: Language, oauth: &str, csrf: &str, status: StatusCode, error: &str) -> Response {
    let policy = st.services.auth.privacy_policy();
    let legal = &st.config.legal;
    let privacy = legal_link(
        lang.text("隐私告知", "Privacy notice"),
        &policy.privacy_url,
        (legal.enabled && (policy.privacy_url.is_empty() || policy.privacy_url == legal.privacy_url()))
            .then_some("legal/privacy"),
        &policy.notice_version,
    );
    let terms = legal_link(
        lang.text("服务条款", "Terms of service"),
        &policy.terms_url,
        (legal.enabled && (policy.terms_url.is_empty() || policy.terms_url == legal.terms_url()))
            .then_some("legal/terms"),
        &policy.terms_version,
    );
    let notice_choice = lang.text("我已阅读当前隐私告知", "I have read the current privacy notice");
    let terms_choice = lang.text("我接受当前服务条款", "I accept the current terms of service");
    let adult = lang.text("我自述已达到所选地区的成年门槛", "I declare that I meet the age of majority in my region");
    let mut region = String::new();
    if policy.hosted {
        let label = lang.text("所在地区", "Your region");
        let choose = lang.text("请选择", "Select a region");
        region.push_str(&format!(
            r#"<p><label for="adult-region">{label}</label> <select id="adult-region" name="adult_region" required><option value="">{choose}</option>"#
        ));
        for entry in &policy.allowed_regions {
            let entry = escape(entry);
            region.push_str(&format!(r#"<option value="{entry}">{entry}</option>"#));
        }
        region.push_str("</select></p>");
    }

    let email = lang.text("登录 ID（邮箱格式）", "Sign-in ID (email format)");
    let email_note = if st.services.auth.password_email_enabled() {
        ""
    } else {
        lang.text("此服务器不发送密码重置邮件。", "This server does not send password reset emails.")
    };
    let password = lang.text("密码", "Password");
    let confirmation = lang.text("确认密码", "Confirm password");
    let display = lang.text("显示名称", "Display name");
    let submit = lang.text("创建账户", "Create account");
    let eligibility = lang.text("隐私、条款和资格", "Privacy, terms and eligibility");
    let action = lang.path("");
    let notice_version = escape(&policy.notice_version);
    let terms_version = escape(&policy.terms_version);
    let error = if error.is_empty() {
        String::new()
    } else {
        format!("<p role=\"alert\" tabindex=\"-1\" autofocus>{}</p>", escape(error))
    };
    let max_name = memoswish_auth::service::MAX_NAME_CHARS;
    let body = format!(
        r#"{error}<form method="post" action="{action}">
<input type="hidden" name="csrf" value="{csrf}">
<input type="hidden" name="oauth" value="{oauth}">
<input type="hidden" name="notice_version" value="{notice_version}">
<input type="hidden" name="terms_version" value="{terms_version}">
<fieldset><legend>{eligibility}</legend>
<p>{privacy} · {terms}</p>
<p><label><input type="checkbox" name="notice" value="yes" required> {notice_choice}</label></p>
<p><label><input type="checkbox" name="terms" value="yes" required> {terms_choice}</label></p>
{region}<p><label><input type="checkbox" name="adult" value="yes" required> {adult}</label></p>
</fieldset>
<p><label for="signup-email">{email}</label> <input id="signup-email" name="email" type="text" inputmode="email" maxlength="254" autocomplete="username" aria-describedby="signup-email-note" required><br><small id="signup-email-note">{email_note}</small></p>
<p><label for="signup-password">{password}</label> <input id="signup-password" name="password" type="password" maxlength="1024" autocomplete="new-password" required></p>
<p><label for="signup-confirm">{confirmation}</label> <input id="signup-confirm" name="confirm_password" type="password" maxlength="1024" autocomplete="new-password" required></p>
<p><label for="signup-display">{display}</label> <input id="signup-display" name="display_name" maxlength="{max_name}" autocomplete="nickname" required></p>
<div hidden><label>Website <input name="website" tabindex="-1" autocomplete="off"></label></div>
<button>{submit}</button></form>"#
    );
    page(lang, oauth, status, lang.text("创建账户", "Create an account"), body)
}

async fn show(State(st): State<AppState>, RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    let lang = Language::from_request(query.as_deref(), &headers);
    if !st.services.auth.password_registration_open() {
        return closed(lang);
    }
    let oauth = form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
        .find_map(|(name, value)| (name == "oauth").then_some(value))
        .unwrap_or_default();
    let oauth = oauth_id(&oauth);
    if let Some(csrf) = csrf_cookie(&headers) {
        return with_csrf_cookie(form_page(&st, lang, oauth, csrf, StatusCode::OK, ""), csrf);
    }
    match memoswish_auth::random_secret("") {
        Ok(csrf) => with_csrf_cookie(form_page(&st, lang, oauth, &csrf, StatusCode::OK, ""), &csrf),
        Err(error) => admission_error(lang, &error),
    }
}

/// 表单令牌有效期。读完隐私告知和条款再提交需要足够时间。
const CSRF_MAX_AGE_SECS: u32 = 3600;

/// 每次渲染表单都续期同一令牌，校验失败后重填的表单不会因最初的期限而失效。
fn with_csrf_cookie(mut response: Response, csrf: &str) -> Response {
    let cookie = format!("{COOKIE}={csrf}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age={CSRF_MAX_AGE_SECS}");
    response.headers_mut().insert(header::SET_COOKIE, cookie.parse().expect("generated cookie"));
    response
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SignupForm {
    csrf: String,
    oauth: String,
    email: String,
    password: String,
    confirm_password: String,
    display_name: String,
    notice: String,
    terms: String,
    adult: String,
    notice_version: String,
    terms_version: String,
    adult_region: String,
    website: String,
}

async fn submit(
    State(st): State<AppState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    form: Result<Form<SignupForm>, FormRejection>,
) -> Response {
    let lang = Language::from_request(query.as_deref(), &headers);
    if !st.services.auth.password_registration_open() {
        return closed(lang);
    }
    let Ok(Form(form)) = form else {
        return admission_error(lang, &CoreError::invalid("invalid signup form"));
    };
    let oauth = oauth_id(&form.oauth);
    let Some(csrf) = csrf_cookie(&headers).filter(|cookie| memoswish_auth::constant_time_equal(cookie, &form.csrf))
    else {
        return message(
            lang,
            StatusCode::FORBIDDEN,
            lang.text("注册表单已失效", "The sign-up form expired"),
            lang.text("请重新打开注册页再提交。", "Open the sign-up page again before submitting."),
        );
    };
    let invalid = |detail| with_csrf_cookie(form_page(&st, lang, oauth, csrf, StatusCode::BAD_REQUEST, detail), csrf);
    if !form.website.is_empty() {
        return invalid(lang.text("无法提交注册。", "Could not submit registration."));
    }
    if form.notice != "yes" || form.terms != "yes" || form.adult != "yes" {
        return invalid(
            lang.text(
                "请确认隐私告知、服务条款和成年资格。",
                "Confirm the privacy notice, terms and adult eligibility.",
            ),
        );
    }
    if form.password != form.confirm_password {
        return invalid(lang.text("两次输入的密码不一致。", "The passwords do not match."));
    }

    let request = RegisterRequest {
        email: form.email,
        password: form.password,
        display_name: form.display_name,
        tenant_name: None,
        consent: Some(RegistrationConsent {
            notice_version: form.notice_version,
            terms_version: form.terms_version,
            adult_region: form.adult_region,
        }),
    };
    match st.services.auth.create_password_account(&request).await {
        Ok(_) => success(&st, &headers, lang, oauth).await,
        Err(error) => {
            let status = StatusCode::from_u16(error.http_status()).expect("HTTP error");
            let detail = match error {
                CoreError::RegistrationPolicyRequired => lang.text(
                    "政策已更新。请查看当前版本，重新确认后再提交。",
                    "The policy was updated. Read and confirm the current versions before submitting again.",
                ),
                CoreError::Conflict(_) => lang.text("该登录 ID 已被使用。", "This sign-in ID is already in use."),
                CoreError::Invalid(_) => lang.text(
                    "请检查登录 ID、密码、显示名称和资格声明。",
                    "Check your sign-in ID, password, display name and eligibility declaration.",
                ),
                _ => return admission_error(lang, &error),
            };
            with_csrf_cookie(form_page(&st, lang, oauth, csrf, status, detail), csrf)
        }
    }
}

async fn success(_st: &AppState, _headers: &HeaderMap, lang: Language, oauth: &str) -> Response {
    // 使用项目元数据的公开源，不依赖部署主机地址。
    let source = Url::parse(env!("CARGO_PKG_REPOSITORY")).expect("repository URL");
    let download = escape(source.join("memoswish-app/releases").expect("relative releases path").as_str());
    let help = escape(source.join("memoswish/blob/main/docs/mcp.md").expect("relative MCP help path").as_str());
    let app_label = lang.text("下载 Android App", "Download the Android app");
    let help_label = lang.text("查看 MCP 连接指南", "Read the MCP connection guide");
    let sign_in =
        lang.text("使用刚才的登录 ID 和密码登录。", "Sign in with the sign-in ID and password you just used.");
    let mut body = format!(
        r#"<p><a href="{download}">{app_label}</a></p><p>{sign_in}</p><p><a href="{help}">{help_label}</a></p>"#
    );
    if !oauth.is_empty() {
        #[cfg(feature = "mcp-oauth")]
        if let Some(service) = &_st.oauth
            && let Ok(path) = service.signup_return(oauth, crate::oauth::cookie(_headers)).await
        {
            let path = escape(&path);
            let label = lang.text("返回 MCP 登录并继续授权", "Return to MCP sign-in and continue authorization");
            body.push_str(&format!(r#"<p><a href="{path}">{label}</a></p>"#));
        } else {
            body.push_str(lang.text(
                "<p>请回到 MCP 客户端，重新开始授权。</p>",
                "<p>Return to your MCP client and start authorization again.</p>",
            ));
        }
    }
    page(lang, "", StatusCode::CREATED, lang.text("账户已创建", "Account created"), body)
}
