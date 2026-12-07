//! 配额策略（算力 / 调用量限额）。

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use memoswish_core::repo::Repository;
use memoswish_core::{CoreError, CoreResult, Principal, community::DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES};
use serde::{Deserialize, Serialize};

pub use crate::resource_limits::ResourceLimits;

/// 计量指标。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metric {
    /// TTS 合成字符数。
    TtsChars,
    /// MCP 工具调用次数。
    McpCalls,
    /// 卡片总写入次数。
    CardWrites,
}

impl Metric {
    /// 全部受控计量指标列表。
    pub const ALL: [Metric; 3] = [Metric::TtsChars, Metric::McpCalls, Metric::CardWrites];

    pub fn as_str(&self) -> &'static str {
        match self {
            Metric::TtsChars => "tts_chars",
            Metric::McpCalls => "mcp_calls",
            Metric::CardWrites => "card_writes",
        }
    }
}

/// 单项指标的周期用量与上限。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageMetricEntry {
    /// 指标标识（`tts_chars` / `mcp_calls` / `card_writes`）。
    pub metric: String,
    /// 当前统计周期内已使用额度。
    pub used: u64,
    /// 当前尚未结算的预留，包含 uncertain。
    #[serde(default)]
    pub held: u64,
    /// 已调用 provider、尚无可结算结果的预留。
    #[serde(default)]
    pub uncertain: u64,
    /// 当前统计周期月度上限；`None` 表示不限额。
    pub limit: Option<u64>,
}

/// 租户配额与月度用量快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    /// 租户 ID。
    pub tenant_id: String,
    /// 兼容旧客户端的固定标识。
    pub plan: String,
    /// 统计周期（`YYYY-MM`）。
    pub period: String,
    /// 各项指标的已用额度与上限。
    pub metrics: Vec<UsageMetricEntry>,
}

/// 当前统计周期（UTC 自然月），例如 `2026-10`。
pub fn current_period() -> String {
    Utc::now().format("%Y-%m").to_string()
}

/// 配额策略：检查并扣减。
#[async_trait]
pub trait QuotaPolicy: Send + Sync {
    /// 策略名，便于日志与 `server-info` 展示。
    fn name(&self) -> &'static str;
    /// 检查剩余额度并原子累加用量；超额时返回 `QuotaExceeded`。
    async fn consume(&self, principal: &Principal, metric: Metric, amount: u64) -> CoreResult<()>;
    /// 查询调用主体所在租户的当前周期配额与用量快照。
    async fn snapshot(&self, principal: &Principal) -> CoreResult<UsageSnapshot>;
    async fn card_write_limit(&self, _tenant: &str) -> CoreResult<Option<i64>> {
        Ok(None)
    }
    fn agent_proposals_per_15_minutes(&self) -> u32 {
        DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES
    }
    /// 准入额度由存储事务与预留一起检查，不伪造后台 Principal。
    async fn tts_limit(&self, _tenant: &str) -> CoreResult<Option<i64>> {
        Ok(None)
    }
}

/// 由部署配置决定上限，复用持久计量和预留。
#[derive(Default)]
pub struct ResourcePolicy {
    repo: Option<Arc<dyn Repository>>,
    limits: ResourceLimits,
}

/// 兼容使用默认不限额策略的库调用方。
pub type Unlimited = ResourcePolicy;

impl ResourcePolicy {
    /// 库调用方可构造不记录用量的默认策略。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录用量，使用默认资源上限。
    pub fn metered(repo: Arc<dyn Repository>) -> Self {
        Self { repo: Some(repo), limits: ResourceLimits::default() }
    }

    pub fn configured(repo: Arc<dyn Repository>, limits: ResourceLimits) -> CoreResult<Self> {
        limits.validate()?;
        Ok(Self { repo: Some(repo), limits })
    }
}

#[async_trait]
impl QuotaPolicy for ResourcePolicy {
    fn name(&self) -> &'static str {
        if self.limits.has_monthly_limits() { "configured" } else { "unlimited" }
    }

    async fn consume(&self, principal: &Principal, metric: Metric, amount: u64) -> CoreResult<()> {
        let Some(repo) = &self.repo else {
            return Ok(());
        };
        let amount = i64::try_from(amount).map_err(|_| CoreError::invalid("usage amount exceeds i64"))?;
        let period = current_period();
        if let Some(limit) = self.limits.limit(metric) {
            if repo.try_add_usage(&principal.tenant_id, metric.as_str(), &period, amount, limit).await?.is_none() {
                return Err(CoreError::QuotaExceeded(format!("{} monthly limit {limit} reached", metric.as_str())));
            }
        } else {
            repo.add_usage(&principal.tenant_id, metric.as_str(), &period, amount).await?;
        }
        Ok(())
    }

    async fn card_write_limit(&self, _tenant: &str) -> CoreResult<Option<i64>> {
        Ok(self.limits.limit(Metric::CardWrites))
    }

    async fn tts_limit(&self, _tenant: &str) -> CoreResult<Option<i64>> {
        Ok(self.limits.limit(Metric::TtsChars))
    }

    fn agent_proposals_per_15_minutes(&self) -> u32 {
        self.limits.agent_proposals_per_15_minutes
    }

    async fn snapshot(&self, principal: &Principal) -> CoreResult<UsageSnapshot> {
        let period = current_period();
        let plan = "self_hosted".into();
        let mut metrics = Vec::with_capacity(Metric::ALL.len());
        for m in Metric::ALL {
            let used = match &self.repo {
                Some(repo) => repo.get_usage(&principal.tenant_id, m.as_str(), &period).await?.max(0) as u64,
                None => 0,
            };
            let (held, uncertain) = match &self.repo {
                Some(repo) if m == Metric::TtsChars => repo.held_speech_usage(&principal.tenant_id, &period).await?,
                Some(repo) if m == Metric::CardWrites => {
                    (repo.held_import_usage(&principal.tenant_id, &period).await?, 0)
                }
                _ => (0, 0),
            };
            metrics.push(UsageMetricEntry {
                metric: m.as_str().to_string(),
                used,
                held: held.max(0) as u64,
                uncertain: uncertain.max(0) as u64,
                limit: self.limits.limit(m).map(|value| value as u64),
            });
        }
        Ok(UsageSnapshot { tenant_id: principal.tenant_id.clone(), plan, period, metrics })
    }
}
