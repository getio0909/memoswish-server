use memoswish_core::{CoreError, CoreResult, community::DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES};
use serde::{Deserialize, Serialize};

use crate::quota::Metric;

/// 部署统一配置的资源上限，月度计量按租户分别累加。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourceLimits {
    /// 每租户每个 UTC 自然月的 TTS 字符上限，省略时不限额。
    pub monthly_tts_chars: Option<i64>,
    /// 每租户每个 UTC 自然月的 MCP 调用上限，省略时不限额。
    pub monthly_mcp_calls: Option<i64>,
    /// 每租户每个 UTC 自然月的卡片写入上限，省略时不限额。
    pub monthly_card_writes: Option<i64>,
    /// 确认主动更新横向部署策略时移除全部月度上限。
    pub acknowledge_unlimited: bool,
    /// 每账户滚动十五分钟内可通过 MCP 提交的提案数，包含已批准和已拒绝的提案。
    pub agent_proposals_per_15_minutes: u32,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            monthly_tts_chars: None,
            monthly_mcp_calls: None,
            monthly_card_writes: None,
            acknowledge_unlimited: false,
            agent_proposals_per_15_minutes: DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES,
        }
    }
}

impl ResourceLimits {
    pub fn has_monthly_limits(&self) -> bool {
        Metric::ALL.into_iter().any(|metric| self.limit(metric).is_some())
    }

    pub fn validate(&self) -> CoreResult<()> {
        if self.acknowledge_unlimited && self.has_monthly_limits() {
            return Err(CoreError::invalid(
                "resource_policy.acknowledge_unlimited cannot be combined with monthly limits",
            ));
        }
        for metric in Metric::ALL {
            if self.limit(metric).is_some_and(|limit| limit < 0) {
                return Err(CoreError::invalid(format!(
                    "resource_policy.monthly_{} must be nonnegative",
                    metric.as_str()
                )));
            }
        }
        if self.agent_proposals_per_15_minutes > DEFAULT_AGENT_PROPOSALS_PER_15_MINUTES {
            return Err(CoreError::invalid("resource_policy.agent_proposals_per_15_minutes must be between 0 and 10"));
        }
        Ok(())
    }

    pub(super) fn limit(&self, metric: Metric) -> Option<i64> {
        match metric {
            Metric::TtsChars => self.monthly_tts_chars,
            Metric::McpCalls => self.monthly_mcp_calls,
            Metric::CardWrites => self.monthly_card_writes,
        }
    }
}
