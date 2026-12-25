//! 注册、授权和分享等网页共用的版式与语言选择。页面不含脚本，样式内嵌并以哈希放行。
use crate::app::AppState;
use axum::{
    Router,
    extract::{RawQuery, State},
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use url::form_urlencoded;

pub(crate) const STYLE: &str = include_str!("web/style.css");

/// [`STYLE`] 的 CSP 哈希；修改样式后由测试提示新值。
macro_rules! style_source {
    () => {
        "style-src 'sha256-DPbRf0Qa25WECnTC/EPj8ierVSJw7rBmd87GuvxU71o='"
    };
}

/// 可提交表单的页面使用的内容安全策略。
pub(crate) const CSP: &str =
    concat!("default-src 'none'; ", style_source!(), "; form-action 'self'; base-uri 'none'; frame-ancestors 'none'");

/// 分享页只展示内容和发音，不提交表单。
pub(crate) const SHARE_CSP: &str = concat!(
    "default-src 'none'; ",
    style_source!(),
    "; media-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"
);

/// 发布确认页另外需要同源脚本和接口。
pub(crate) const CONFIRM_CSP: &str = concat!(
    "default-src 'none'; ",
    style_source!(),
    "; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
);

const LOGO: &str = include_str!("web/logo.svg");

#[derive(Clone, Copy, PartialEq, Eq)]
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

    pub(crate) fn text<'a>(self, zh: &'a str, en: &'a str) -> &'a str {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }

    pub(crate) fn tag(self) -> &'static str {
        match self {
            Self::Zh => "zh-CN",
            Self::En => "en",
        }
    }

    pub(crate) fn brand(self) -> &'static str {
        match self {
            Self::Zh => env!("BRAND_ZH_PRODUCT"),
            Self::En => env!("BRAND_EN_PRODUCT"),
        }
    }
}

/// 一张网页。除 `title` 外的字段都是已经转义的 HTML。
pub(crate) struct Page<'a> {
    pub lang: Language,
    pub title: &'a str,
    /// 追加到 `<head>` 的内容，例如分享预览。
    pub head: &'a str,
    /// 页首右侧的链接。
    pub nav: &'a str,
    pub body: &'a str,
    /// 阅读内容的页面使用较宽的版面。
    pub wide: bool,
}

impl Page<'_> {
    pub(crate) fn render(&self) -> String {
        let brand = crate::legal::escape_html(self.lang.brand());
        format!(
            "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title} · {brand}</title>{head}<style>{STYLE}</style></head><body{class}><div class=\"top\">{LOGO}<strong>{brand}</strong><nav>{nav}</nav></div><main>{body}</main></body></html>",
            lang = self.lang.tag(),
            title = crate::legal::escape_html(self.title),
            head = self.head,
            class = if self.wide { " class=\"wide\"" } else { "" },
            nav = self.nav,
            body = self.body,
        )
    }
}

/// 服务器首页：在浏览器打开服务器地址的人能知道这是什么、下一步做什么。
pub(crate) fn router() -> Router<AppState> {
    Router::new().route("/", get(home))
}

async fn home(State(st): State<AppState>, RawQuery(query): RawQuery, headers: HeaderMap) -> Response {
    let lang = Language::from_request(query.as_deref(), &headers);
    let nav = match lang {
        Language::Zh => r#"<a href="?lang=en" lang="en">English</a>"#,
        Language::En => r#"<a href="?lang=zh" lang="zh-CN">简体中文</a>"#,
    };
    let title = lang.text("这是一台 Memoswish 服务器", "This is a Memoswish server");
    let download = crate::legal::escape_html(&download_url());
    let mut body = format!(
        "<h1>{title}</h1><p>{}</p><p><a class=\"button\" href=\"{download}\">{}</a></p>",
        lang.text(
            "在手机 App 里学习保存在这台服务器上的卡片。",
            "Study the cards kept on this server with the phone app."
        ),
        lang.text("下载 Android App", "Download the Android app"),
    );
    if st.services.auth.password_registration_open() {
        body.push_str(&format!(
            "<p><a class=\"button plain\" href=\"signup\">{}</a></p>",
            lang.text("创建账户", "Create an account")
        ));
    }
    body.push_str(&format!(
        "<p class=\"quiet\">{}</p>",
        lang.text(
            "如果 App 没有自动连接到这里，请选择“使用自己的服务器”，填写本页的网址。",
            "If the app doesn’t connect here by itself, choose “Use your own server” and enter this page’s address.",
        )
    ));
    let html = Page { lang, title, head: "", nav, body: &body, wide: false }.render();
    let mut response = Html(html).into_response();
    crate::admin::secure_headers(&mut response, false);
    response.headers_mut().insert(header::VARY, HeaderValue::from_static("Accept-Language"));
    response
}

/// App 的下载页，使用项目元数据的公开源，不依赖部署主机地址。
pub(crate) fn download_url() -> String {
    let source = url::Url::parse(env!("CARGO_PKG_REPOSITORY")).expect("repository URL");
    source.join("memoswish-app/releases").expect("relative releases path").into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use sha2::Digest;

    #[test]
    fn the_style_hash_matches_the_embedded_style_sheet() {
        let hash = base64::engine::general_purpose::STANDARD.encode(sha2::Sha256::digest(STYLE));
        for policy in [CSP, SHARE_CSP, CONFIRM_CSP] {
            assert!(policy.contains(&format!("style-src 'sha256-{hash}'")), "update style_source! to sha256-{hash}");
        }
        assert!(!STYLE.contains('<'));
    }
}
