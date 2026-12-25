//! 浏览器开户复用密码入口的准入及账户事务。
use crate::{
    app::AppState,
    legal::escape_html as escape,
    web::{Language, Page},
};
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

fn signup_path(lang: Language, oauth: &str) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("lang", lang.text("zh", "en"));
    if !oauth.is_empty() {
        query.append_pair("oauth", oauth);
    }
    escape(&format!("signup?{}", query.finish()))
}

fn page(lang: Language, oauth: &str, status: StatusCode, title: &str, body: String) -> Response {
    let nav = match lang {
        Language::Zh => format!(r#"<a href="{}" lang="en">English</a>"#, signup_path(Language::En, oauth)),
        Language::En => format!(r#"<a href="{}" lang="zh-CN">简体中文</a>"#, signup_path(Language::Zh, oauth)),
    };
    let body = format!("<h1>{}</h1>{body}", escape(title));
    (status, Html(Page { lang, title, head: "", nav: &nav, body: &body, wide: false }.render())).into_response()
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

fn legal_link(label: &str, configured: &str, builtin: Option<&str>) -> String {
    let url = builtin.or_else(|| {
        Url::parse(configured)
            .ok()
            .filter(|u| {
                u.scheme() == "https" && u.host().is_some() && u.username().is_empty() && u.password().is_none()
            })
            .map(|_| configured)
    });
    let label = escape(label);
    // 在新标签页打开，读完条款后已填写的内容还在。
    url.map_or_else(
        || label.clone(),
        |url| format!("<a href=\"{}\" target=\"_blank\" rel=\"noopener\">{label}</a>", escape(url)),
    )
}

/// 校验失败后保留已填写的内容；密码和确认必须重新输入。
#[derive(Default, Clone, Copy)]
struct Filled<'a> {
    email: &'a str,
    display_name: &'a str,
}

fn form_page(
    st: &AppState,
    lang: Language,
    oauth: &str,
    csrf: &str,
    status: StatusCode,
    error: &str,
    filled: Filled<'_>,
) -> Response {
    let policy = st.services.auth.privacy_policy();
    let legal = &st.config.legal;
    let privacy = legal_link(
        lang.text("隐私告知", "privacy notice"),
        &policy.privacy_url,
        (legal.enabled && (policy.privacy_url.is_empty() || policy.privacy_url == legal.privacy_url()))
            .then_some("legal/privacy"),
    );
    let terms = legal_link(
        lang.text("服务条款", "terms of service"),
        &policy.terms_url,
        (legal.enabled && (policy.terms_url.is_empty() || policy.terms_url == legal.terms_url()))
            .then_some("legal/terms"),
    );
    let agree = match lang {
        Language::Zh => format!("我已阅读{privacy}，并接受{terms}"),
        Language::En => format!("I have read the {privacy} and accept the {terms}"),
    };
    let versions = if policy.notice_version.is_empty() && policy.terms_version.is_empty() {
        String::new()
    } else {
        let label = lang.text("当前版本", "Current versions");
        format!(
            "<p class=\"quiet\">{label}{}{} · {}</p>",
            lang.text("：", ": "),
            escape(&policy.notice_version),
            escape(&policy.terms_version)
        )
    };
    let mut region = String::new();
    let mut adult = lang
        .text("我自述已达到所在地区的成年年龄", "I declare that I have reached the age of majority where I live")
        .to_string();
    match policy.allowed_regions.as_slice() {
        // 只开放一个地区时，直接在声明里写明，不再单独选择。
        [only] if policy.hosted => {
            let only = escape(only);
            adult = match lang {
                Language::Zh => format!("我自述居住在“{only}”，并已达到当地的成年年龄"),
                Language::En => {
                    format!("I declare that I live in this region and have reached the age of majority there: {only}")
                }
            };
            region = format!(r#"<input type="hidden" name="adult_region" value="{only}">"#);
        }
        regions if policy.hosted => {
            let label = lang.text("所在地区", "Your region");
            let choose = lang.text("请选择", "Select a region");
            region = format!(
                r#"<label for="adult-region">{label}</label><select id="adult-region" name="adult_region" required><option value="">{choose}</option>"#
            );
            for entry in regions {
                let entry = escape(entry);
                region.push_str(&format!(r#"<option value="{entry}">{entry}</option>"#));
            }
            region.push_str("</select>");
        }
        _ => {}
    }

    let email = lang.text("邮箱", "Email");
    let email_note = if st.services.auth.password_email_enabled() {
        lang.text("用来登录和找回密码。", "You sign in with it and can use it to reset your password.")
    } else {
        lang.text(
            "用来登录。此服务器不发送密码重置邮件，请保存好密码。",
            "You sign in with it. This server does not send password reset emails, so keep your password safe.",
        )
    };
    let password = lang.text("密码", "Password");
    let password_note = lang.text("至少 8 个字符。", "At least 8 characters.");
    let confirmation = lang.text("再输入一次密码", "Password again");
    let display = lang.text("你的称呼", "Your name");
    let submit = lang.text("创建账户", "Create account");
    let existing = lang.text("已经有账户了？直接在 App 里登录。", "Already have an account? Sign in from the app.");
    let action = signup_path(lang, "");
    let notice_version = escape(&policy.notice_version);
    let terms_version = escape(&policy.terms_version);
    let email_value = escape(filled.email);
    let name_value = escape(filled.display_name);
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
<label for="signup-display">{display}</label><input id="signup-display" name="display_name" value="{name_value}" maxlength="{max_name}" autocomplete="nickname" required>
<label for="signup-email">{email}</label><input id="signup-email" name="email" value="{email_value}" type="text" inputmode="email" maxlength="254" autocomplete="username" autocapitalize="none" aria-describedby="signup-email-note" required><small id="signup-email-note">{email_note}</small>
<label for="signup-password">{password}</label><input id="signup-password" name="password" type="password" minlength="8" maxlength="1024" autocomplete="new-password" aria-describedby="signup-password-note" required><small id="signup-password-note">{password_note}</small>
<label for="signup-confirm">{confirmation}</label><input id="signup-confirm" name="confirm_password" type="password" minlength="8" maxlength="1024" autocomplete="new-password" required>
{region}
<label class="check"><input type="checkbox" name="agree" value="yes" required><span>{agree}</span></label>
<label class="check"><input type="checkbox" name="adult" value="yes" required><span>{adult}</span></label>
<div hidden><label>Website <input name="website" tabindex="-1" autocomplete="off"></label></div>
<button>{submit}</button></form>{versions}<p class="quiet">{existing}</p>"#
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
        return with_csrf_cookie(form_page(&st, lang, oauth, csrf, StatusCode::OK, "", Filled::default()), csrf);
    }
    match memoswish_auth::random_secret("") {
        Ok(csrf) => with_csrf_cookie(form_page(&st, lang, oauth, &csrf, StatusCode::OK, "", Filled::default()), &csrf),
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
    agree: String,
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
    let filled = Filled { email: &form.email, display_name: &form.display_name };
    let invalid =
        |detail| with_csrf_cookie(form_page(&st, lang, oauth, csrf, StatusCode::BAD_REQUEST, detail, filled), csrf);
    if !form.website.is_empty() {
        return invalid(lang.text("无法提交注册。", "Could not submit registration."));
    }
    if form.agree != "yes" || form.adult != "yes" {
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
        email: form.email.clone(),
        password: form.password,
        display_name: form.display_name.clone(),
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
                CoreError::Conflict(_) => lang.text(
                    "这个邮箱已经注册过，可以直接登录。",
                    "This email is already in use. You can sign in with it.",
                ),
                CoreError::Invalid(_) => lang.text(
                    "请检查邮箱、密码、称呼和两项确认。",
                    "Check your email, password, name and both confirmations.",
                ),
                _ => return admission_error(lang, &error),
            };
            with_csrf_cookie(form_page(&st, lang, oauth, csrf, status, detail, filled), csrf)
        }
    }
}

async fn success(_st: &AppState, _headers: &HeaderMap, lang: Language, oauth: &str) -> Response {
    let sign_in = lang.text(
        "打开 App，用刚才的邮箱和密码登录，就可以开始学习。",
        "Open the app and sign in with the email and password you just used to start studying.",
    );
    let download = escape(&crate::web::download_url());
    let app_label = lang.text("下载 Android App", "Download the Android app");
    let mut body = format!(r#"<p>{sign_in}</p><p><a class="button" href="{download}">{app_label}</a></p>"#);
    if !oauth.is_empty() {
        #[cfg(feature = "mcp-oauth")]
        if let Some(service) = &_st.oauth
            && let Ok(path) = service.signup_return(oauth, crate::oauth::cookie(_headers)).await
        {
            let path = escape(&path);
            let label = lang.text("返回 MCP 登录并继续授权", "Return to MCP sign-in and continue authorization");
            body = format!(r#"<p><a class="button" href="{path}">{label}</a></p>{body}"#);
        } else {
            body.push_str(lang.text(
                "<p>请回到 MCP 客户端，重新开始授权。</p>",
                "<p>Return to your MCP client and start authorization again.</p>",
            ));
        }
    }
    page(lang, "", StatusCode::CREATED, lang.text("账户已创建", "Account created"), body)
}
