//! Memoswish 认证与权限：
//!
//! - 单用户自托管模式：无需登录，所有请求映射为本地所有者（`Principal::local_owner`）。
//! - 多租户模式：JWT（App 登录）+ API Token（`ltk_` 前缀，供 AI Agent / MCP 使用，可限定 scope）。
//! - MCP OAuth：独立能力下的浏览器同意、受众绑定令牌与 refresh 家族。
//! - 配额：`QuotaPolicy` 接口与配置驱动的 `ResourcePolicy`。

mod flow;
pub use flow::{equal as constant_time_equal, secret as random_secret};
mod lifecycle;
#[cfg(feature = "mcp-oauth")]
pub mod oauth;
pub mod oauth_config;
#[cfg(feature = "oidc")]
pub mod oidc;
pub mod oidc_config;
pub mod password;
mod public_url;
pub mod quota;
pub mod ratelimit;
mod resource_limits;
pub mod service;
pub mod token;

pub use quota::{Metric, QuotaPolicy, Unlimited, UsageMetricEntry, UsageSnapshot};
pub use ratelimit::RateLimiter;
pub use service::{AuthConfig, AuthService, CreatedToken};

pub mod sessions;

#[cfg(feature = "oidc")]
pub mod keys;

pub mod privacy;

pub mod password_lifecycle;

mod access;
