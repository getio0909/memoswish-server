//! 对外安装路径与代理共用无歧义的路径段；域名、端口由 URL 解析器校验。
use url::Url;

pub(crate) fn is_https_base(parsed: &Url) -> bool {
    parsed.scheme() == "https"
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
}

pub(crate) fn is_canonical_https(raw: &str, parsed: &Url) -> bool {
    is_https_base(parsed)
        && parsed.as_str().trim_end_matches('/') == raw.trim_end_matches('/')
        && valid_path(raw, parsed)
}

fn valid_path(raw: &str, parsed: &Url) -> bool {
    let Some((_, rest)) = raw.split_once("://") else {
        return false;
    };
    let path = rest.split_once('/').map_or("", |(_, path)| path);
    let canonical = parsed.path().strip_prefix('/').unwrap_or(parsed.path());
    path == canonical
        && !raw.contains('\\')
        && (path.is_empty()
            || path.strip_suffix('/').unwrap_or(path).split('/').all(|segment| {
                !segment.is_empty()
                    && segment != "."
                    && segment != ".."
                    && segment.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
            }))
}
