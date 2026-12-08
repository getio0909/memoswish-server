//! 只在比较时解码，公开正文与署名保留提交的原文。
use aho_corasick::AhoCorasick;
use memoswish_core::{CoreError, CoreResult};
use percent_encoding::percent_decode_str;
use std::collections::HashSet;
use url::Url;

pub(super) struct SnapshotPrivacy {
    tokens: AhoCorasick,
    base: Option<Url>,
}

fn decoded(text: &str) -> std::borrow::Cow<'_, str> {
    percent_decode_str(text).decode_utf8_lossy()
}

impl SnapshotPrivacy {
    pub(super) fn new(values: HashSet<String>, base: Option<&str>) -> CoreResult<Self> {
        // 公开契约中保留的曲目标识不会因为出现在当前卡片或旧修订中变为私有值。
        let private = values.iter().filter(|v| !v.is_empty()).filter(|id| {
            use serde::Deserialize;
            if !id.starts_with("bgm_") {
                return true;
            }
            let wire = serde::de::value::StrDeserializer::<serde::de::value::Error>::new(id);
            memoswish_protocol::CommunityBgmPreset::deserialize(wire).is_err()
        });
        let tokens = AhoCorasick::new(private.map(|v| decoded(v).to_lowercase()))
            .map_err(|_| CoreError::internal("could not index private identifiers"))?;
        let base = base.map(Url::parse).transpose().map_err(|_| CoreError::internal("invalid community base URL"))?;
        Ok(Self { tokens, base })
    }

    pub(super) fn private_text(&self, text: &str) -> bool {
        private_text_pattern(text, self.base.as_ref()) || self.tokens.is_match(&decoded(text).to_lowercase())
    }

    pub(super) fn private_value(&self, value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::String(s) => self.private_text(s),
            serde_json::Value::Array(a) => a.iter().any(|v| self.private_value(v)),
            serde_json::Value::Object(o) => o.values().any(|v| self.private_value(v)),
            _ => false,
        }
    }
}

// 先划分正文和链接，再解码查询名，带编码空格的路径仍作为完整地址处理。
fn publication_url(text: &str, base: Option<&Url>) -> bool {
    text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`')).any(|word| {
        let raw = word.trim_end_matches([')', ']', '}', '.', ',', '。', '）', '」', '\'']);
        let reference = decoded(raw);
        if let Some((_, fields)) = reference.split_once(['?', '#'])
            && fields
                .split(['?', '#', ';'])
                .any(|fields| url::form_urlencoded::parse(fields.as_bytes()).any(|(name, _)| credential_name(&name)))
        {
            return true;
        }
        base.is_some_and(|base| {
            contains_private_route(raw, base) || (raw != reference && contains_private_route(&reference, base))
        })
    })
}

fn credential_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("x-amz-")
        || matches!(name.as_str(), "apikey" | "accesstoken" | "sessionid")
        || name.split(['_', '-', '.']).any(|part| {
            matches!(
                part,
                "token"
                    | "code"
                    | "secret"
                    | "key"
                    | "signature"
                    | "sig"
                    | "auth"
                    | "session"
                    | "password"
                    | "state"
                    | "nonce"
                    | "launch"
            )
        })
}

fn contains_private_route(word: &str, base: &Url) -> bool {
    // 先只解析主机；外站的长路径和正文内的多条链接均不参与本实例路由比较。
    word.match_indices("//").any(|(pos, _)| {
        let rest = &word[pos + 2..];
        let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or_default();
        if authority.is_empty() {
            return false;
        }
        let Ok(mut origin) = base.join(&format!("//{authority}")) else { return false };
        if origin.host_str().map(|h| h.trim_end_matches('.')) != base.host_str().map(|h| h.trim_end_matches('.'))
            || origin.port() != base.port()
        {
            return false;
        }
        let path = rest[authority.len()..].split(['?', '#']).next().unwrap_or_default();
        origin.set_path(path);
        let path = decoded(origin.path());
        let mount = decoded(base.path());
        let Some(route) = path.strip_prefix(mount.trim_end_matches('/')) else { return false };
        (route.is_empty() || route.starts_with('/'))
            && !(route == "/v1/community/feed"
                || route.strip_prefix("/c/").is_some_and(|id| !id.is_empty() && !id.contains('/')))
    })
}

fn base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

fn contains_credential(text: &str) -> bool {
    // API 密钥由两个 UUID 的十六进制表示拼成；会话及 OAuth/OIDC 凭据使用 32 字节随机数。
    let opaque = text.match_indices("lt").any(|(start, _)| {
        let token = &text[start..];
        if let Some(tail) = token.strip_prefix("ltk_") {
            return tail.as_bytes().get(..64).is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit));
        }
        [
            "lts_at_",
            "lts_rt_",
            "lto_at_",
            "lto_rt_",
            "lto_cs_",
            "lto_bs_",
            "lto_csrf_",
            "lto_code_",
            "lto_req_",
            "lto_grant_",
            "lto_client_",
            "lti_",
        ]
        .iter()
        .any(|prefix| {
            token
                .strip_prefix(prefix)
                .and_then(|s| s.as_bytes().get(..43))
                .is_some_and(|s| s.iter().copied().all(base64url))
        })
    });
    // 旧版 HS256 会话包含两个 JSON 段和 32 字节签名。
    opaque
        || text.match_indices(".eyJ").any(|(dot, _)| {
            let header = text[..dot]
                .rsplit(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
                .next()
                .unwrap_or_default();
            let Some((payload, signature)) = text[dot + 1..].split_once('.') else { return false };
            header.contains("eyJ")
                && payload.bytes().all(base64url)
                && signature.as_bytes().get(..43).is_some_and(|s| s.iter().copied().all(base64url))
        })
}

pub(super) fn private_text_pattern(s: &str, base: Option<&Url>) -> bool {
    if publication_url(s, base) {
        return true;
    }
    let s = decoded(s);
    let email = s.match_indices('@').any(|(at, _)| {
        s[..at].ends_with(|c: char| !c.is_whitespace())
            && s[at + 1..].starts_with(|c: char| c.is_alphanumeric() || c == '[')
    });
    let lower = s.to_ascii_lowercase();
    let embedded_data = lower.match_indices("data:").any(|(start, _)| {
        let preceding = lower[..start].chars().next_back();
        if preceding.is_some_and(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-')) {
            return false;
        }
        let header = &lower[start + "data:".len()..];
        header
            .split_once(',')
            .is_some_and(|(params, _)| params.bytes().all(|ch| ch.is_ascii_graphic() && !b"<>\"".contains(&ch)))
    });
    email
        || contains_credential(&s)
        || embedded_data
        || ["tenants/", "tenants%2f", "/assets/", "/assets%2f", "%2fassets/", "%2fassets%2f", "file://"]
            .iter()
            .any(|p| lower.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn community_preset_ids_are_public_and_other_tracks_remain_private() {
        let public = ["bgm_calm_pad", "bgm_focus_pad", "bgm_upbeat_pulse", "bgm_epic_drone"];
        let private = "bgm_calm_pad_custom";
        let values = public.into_iter().chain([private]).map(str::to_owned).collect();
        let scan = SnapshotPrivacy::new(values, None).unwrap();
        for preset in public {
            assert!(!scan.private_text(preset));
        }
        assert!(scan.private_text(private));
        let alias = SnapshotPrivacy::new(HashSet::from(["BGM_%63ALM_PAD".into()]), None).unwrap();
        assert!(alias.private_text("BGM_%63ALM_PAD"));
    }

    #[test]
    fn credential_names_in_urls_are_checked_in_prose_even_without_an_instance_base() {
        for name in [
            "ToKeN",
            "c%6fde",
            "client_secret",
            "api-key",
            "Signature",
            "sig",
            "X-AmZ-Date",
            "auth",
            "SESSION",
            "password",
            "state",
            "nonce",
            "launch",
        ] {
            for marker in ["?page=1&", "#", "#/callback?"] {
                let text = format!("A source (https://example.com/part%20one{marker}{name}=example).");
                assert!(publication_url(&text, None), "{text}");
            }
        }
        for text in ["A list;key points", "The key = 4", "Read https://example.com/page?topic=token#notes"] {
            assert!(!publication_url(text, None), "{text}");
        }
    }

    #[test]
    fn instance_links_respect_mount_and_public_route_boundaries() {
        let base = Url::parse("https://example.com/study%20guide/").unwrap();
        for text in [
            "See (HtTpS://EXAMPLE.COM:443/study%20guide/v1/auth/reset)",
            "//example.com/study%20guide/c/old/../../community/confirm/item",
            "https://example.com/study%20guide/c/chapter%3Fone/private",
            "Read https://example.com/other?next=https%3A%2F%2Fexample.com%2Fstudy%20guide%2Fv1%2Fme",
        ] {
            assert!(publication_url(text, Some(&base)), "{text}");
        }
        for text in [
            "See (https://example.com/study%20guide/v1/community/feed).",
            "https://example.com/study%20guide/c/starter-paper-folds",
            "https://example.com/study%20guidebook/v1/auth/reset",
            "https://example.com:8443/study%20guide/v1/auth/reset",
        ] {
            assert!(!publication_url(text, Some(&base)), "{text}");
        }
    }
}
