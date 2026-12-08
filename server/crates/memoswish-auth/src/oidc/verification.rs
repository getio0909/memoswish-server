//! 登录令牌保留 OIDC 的 JOSE 头限制、标准声明类型和扩展字段。
use jsonwebtoken::Header;
use serde::{Deserialize, Deserializer, de};
use serde_json::{Map, Value};
use std::fmt;

pub(super) fn login_header_allowed(header: &Header) -> bool {
    header.crit.is_none()
        && header.cty.is_none()
        && header.typ.as_ref().is_none_or(|typ| {
            ["JWT", "application/jwt", "JOSE", "application/jose"]
                .iter()
                .any(|allowed| typ.eq_ignore_ascii_case(allowed))
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StandardClaim {
    LocalizedText,
    Text,
    Subject,
    Boolean,
    Address,
    Timestamp,
}

impl StandardClaim {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "name" | "given_name" | "family_name" | "middle_name" | "nickname" | "profile" | "picture" | "website" => {
                Self::LocalizedText
            }
            "email" | "preferred_username" | "gender" | "birthday" | "birthdate" | "zoneinfo" | "locale"
            | "phone_number" => Self::Text,
            "sub" => Self::Subject,
            "email_verified" | "phone_number_verified" => Self::Boolean,
            "address" => Self::Address,
            "updated_at" => Self::Timestamp,
            _ => return None,
        })
    }
}

// 先按地址字段的类型解码，保留 null 与扩展成员，同时检查尚未被 JSON 映射覆盖的重复键。
struct AddressClaim(Map<String, Value>);

impl<'de> Deserialize<'de> for AddressClaim {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct AddressVisitor;
        impl<'de> de::Visitor<'de> for AddressVisitor {
            type Value = AddressClaim;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an OIDC address object")
            }
            fn visit_map<M: de::MapAccess<'de>>(self, mut input: M) -> Result<AddressClaim, M::Error> {
                let mut address = Map::new();
                while let Some(key) = input.next_key::<String>()? {
                    let value = match key.as_str() {
                        "formatted" | "street_address" | "locality" | "region" | "postal_code" | "country" => {
                            if address.contains_key(&key) {
                                return Err(de::Error::custom("duplicate OIDC address field"));
                            }
                            Value::from(input.next_value::<Option<String>>()?)
                        }
                        _ => input.next_value()?,
                    };
                    address.insert(key, value);
                }
                Ok(AddressClaim(address))
            }
        }
        d.deserialize_map(AddressVisitor)
    }
}

fn numeric_date(value: &Value) -> bool {
    if let Some(seconds) = value.as_i64() {
        return chrono::DateTime::from_timestamp(seconds, 0).is_some();
    }
    value.as_f64().is_some_and(|n| {
        let seconds = n.floor();
        let nanos = ((n - seconds) * 1e9).floor() as u32;
        chrono::DateTime::from_timestamp(seconds as i64, nanos).is_some()
    })
}

fn valid_claim(key: &str, claim: Option<StandardClaim>, value: &Value) -> bool {
    let optional_text = value.is_string() || value.is_null();
    match claim {
        Some(StandardClaim::LocalizedText | StandardClaim::Text) => optional_text,
        Some(StandardClaim::Subject) => value.is_string(),
        Some(StandardClaim::Boolean) => {
            value.is_null() || value.is_boolean() || matches!(value.as_str(), Some("true" | "false"))
        }
        Some(StandardClaim::Timestamp) => value.is_null() || numeric_date(value),
        Some(StandardClaim::Address) => true,
        None => match key {
            "acr" | "at_hash" | "c_hash" => optional_text,
            "amr" => value.is_null() || value.as_array().is_some_and(|v| v.iter().all(Value::is_string)),
            "auth_time" => value.is_null() || numeric_date(value),
            "exp" => numeric_date(value),
            _ => true,
        },
    }
}

pub(super) struct LoginClaims(pub Value);

impl<'de> Deserialize<'de> for LoginClaims {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ClaimsVisitor;
        impl<'de> de::Visitor<'de> for ClaimsVisitor {
            type Value = LoginClaims;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an OIDC claims object")
            }
            fn visit_map<M: de::MapAccess<'de>>(self, mut input: M) -> Result<LoginClaims, M::Error> {
                let mut claims = Map::new();
                let mut unlocalized = std::collections::HashSet::new();
                while let Some(key) = input.next_key::<String>()? {
                    let (name, tag) = key.split_once('#').unwrap_or((&key, ""));
                    let claim = StandardClaim::named(name);
                    if let Some(kind) = claim {
                        if tag.is_empty() {
                            // 空语言标签与无标签共用槽位。返回值仍保留签名中的原始拼写。
                            if !unlocalized.insert(name.to_owned()) {
                                return Err(de::Error::custom("duplicate OIDC claim"));
                            }
                        } else if kind != StandardClaim::LocalizedText {
                            return Err(de::Error::custom("unexpected OIDC claim language tag"));
                        }
                    }
                    let value = if claim == Some(StandardClaim::Address) {
                        input.next_value::<Option<AddressClaim>>()?.map_or(Value::Null, |a| Value::Object(a.0))
                    } else {
                        input.next_value()?
                    };
                    if !valid_claim(&key, claim, &value) || claims.insert(key, value).is_some() {
                        return Err(de::Error::custom("invalid or duplicate OIDC claim"));
                    }
                }
                Ok(LoginClaims(Value::Object(claims)))
            }
        }
        d.deserialize_map(ClaimsVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicate_nonce_and_preserves_unknown_extensions() {
        assert!(serde_json::from_str::<LoginClaims>(r#"{"nonce":"first","nonce":"second"}"#).is_err());
        let c: LoginClaims =
            serde_json::from_str(r#"{"name#zh":"测试","email_verified":"true","custom":{"x":1}}"#).unwrap();
        assert_eq!(c.0["custom"]["x"], 1);
    }

    #[test]
    fn standard_claim_types_match_the_login_profile() {
        use serde_json::json;
        for (names, valid, invalid) in [
            (
                &["name", "given_name", "family_name", "middle_name", "nickname", "profile", "picture", "website"][..],
                vec![json!("text"), Value::Null],
                vec![json!(false), json!({})],
            ),
            (
                &[
                    "preferred_username",
                    "email",
                    "gender",
                    "birthday",
                    "birthdate",
                    "zoneinfo",
                    "locale",
                    "phone_number",
                ],
                vec![json!("text"), Value::Null],
                vec![json!(1), json!([])],
            ),
            (
                &["email_verified", "phone_number_verified"],
                vec![json!(true), json!(false), json!("true"), json!("false"), Value::Null],
                vec![json!(1), json!("True"), json!("yes")],
            ),
            (
                &["updated_at", "auth_time"],
                vec![json!(0), json!(-1.5), Value::Null],
                vec![json!("2025-01-01T00:00:00Z"), json!(1e20)],
            ),
            (&["acr", "at_hash", "c_hash"], vec![json!("text"), Value::Null], vec![json!([])]),
            (&["amr"], vec![json!(["pwd"]), Value::Null], vec![json!("pwd"), json!([1])]),
        ] {
            for name in names {
                for (samples, expected) in [(&valid, true), (&invalid, false)] {
                    for sample in samples {
                        let claims = json!({*name: sample});
                        assert_eq!(serde_json::from_value::<LoginClaims>(claims).is_ok(), expected, "{name}={sample}");
                    }
                }
            }
        }
        for key in [
            "sub",
            "preferred_username",
            "email",
            "gender",
            "birthday",
            "birthdate",
            "zoneinfo",
            "locale",
            "phone_number",
            "email_verified",
            "phone_number_verified",
            "address",
            "updated_at",
        ] {
            let claims = json!({format!("{key}#zh"): Value::Null});
            assert!(serde_json::from_value::<LoginClaims>(claims).is_err(), "{key}");
        }
        for field in ["formatted", "street_address", "locality", "region", "postal_code", "country"] {
            for value in [r#"null"#, r#""text""#] {
                let raw = format!(r#"{{"address":{{"{field}":{value},"{field}":"text"}}}}"#);
                assert!(serde_json::from_str::<LoginClaims>(&raw).is_err(), "{field}");
            }
            assert!(serde_json::from_value::<LoginClaims>(json!({"address":{field:1}})).is_err(), "{field}");
        }
    }
}
