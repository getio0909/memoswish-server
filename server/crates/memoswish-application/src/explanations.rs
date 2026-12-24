//! 请求取消后仍由 OperationTracker 持有；重放只读原责任，绝不重发。
use crate::Services;
use memoswish_content::explain::*;
use memoswish_core::{CoreError, CoreResult, Principal, explanations::*};
use memoswish_protocol::{CardExplanation, ExplainDisposition, ExplainOperation, ExplainRequest};

/// API 角色等待执行角色结果的上限；超出后返回当前回执和本地解释。
const HANDOFF_WAIT: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 1 } else { 25 });
const HANDOFF_POLL: std::time::Duration = std::time::Duration::from_millis(200);
/// 结算与发布正文是两个事务；看到已结算后再等这么久，正文未发布（如内容不合法）时才返回。
const HANDOFF_PUBLISH_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

impl Services {
    fn external_explanation_budget(&self) -> CoreResult<Option<&ExplanationPolicy>> {
        let cfg = self.content.explanation_config();
        let budget = cfg.budget.as_ref().filter(|policy| {
            external_profile_supported(cfg)
                && policy
                    .validate(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|v| v.as_millis() as i64)
                            .unwrap_or(i64::MAX),
                    )
                    .is_ok()
        });
        // 非执行角色仍可受理并持久预留，外部请求由执行角色通过交接完成。
        Ok(budget)
    }

    /// 实例是否能受理新的外部解析；具体请求仍须通过用户授权和持久预算准入。
    pub fn external_explanation_enabled(&self) -> bool {
        matches!(self.external_explanation_budget(), Ok(Some(_)))
            && memoswish_core::privacy::purpose_version(self.auth.privacy_policy(), "external_ai").is_some()
    }

    pub async fn reconcile_explanation_request(
        &self,
        p: &Principal,
        key: &str,
        request: &memoswish_protocol::ExplainReconcileRequest,
    ) -> CoreResult<ExplainOperation> {
        p.require(memoswish_core::Permission::BillingManage)?;
        if !self.media.executes_work() {
            return Err(CoreError::Unavailable("explanation settlement is not available in this role".into()));
        }
        let evidence = match (request.input_tokens, request.output_tokens, &request.not_charged_reference_sha256) {
            (Some(input_tokens), Some(output_tokens), None) if input_tokens >= 0 && output_tokens >= 0 => {
                ExplanationEvidence::Usage(ExplanationUsage { input_tokens, output_tokens })
            }
            (None, None, Some(reference_sha256)) => {
                ExplanationEvidence::NotCharged { reference_sha256: reference_sha256.clone() }
            }
            _ => return Err(CoreError::invalid("provide usage or affirmative no-charge evidence, exclusively")),
        };
        let services = self.clone();
        let p = p.clone();
        let key = key.to_owned();
        // 核账与自动结算共享关闭准入和任务归属，传输取消不能丢弃已接收的财务写入。
        self.operations
            .spawn(async move {
                services.content.explanation_repository().reconcile_explanation(&p, &key, &evidence).await
            })?
            .await
            .map_err(|_| {
                CoreError::Unavailable(
                    "explanation settlement owner interrupted; look up original request identity".into(),
                )
            })?
    }

    pub(super) async fn explain_request(
        &self,
        p: &Principal,
        card_id: &str,
        request: &ExplainRequest,
    ) -> CoreResult<CardExplanation> {
        let Some(key) = request.request_id.as_deref() else {
            // 旧客户端缺持久身份时保留本地功能，不生成一次性付费身份。
            return self.content.explain_card(p, card_id, request).await;
        };
        validate_id(key)?;
        let services = self.clone();
        let p = p.clone();
        let card_id = card_id.to_string();
        let request = request.clone();
        self.operations.spawn(async move { services.explain_owned(&p, &card_id, &request).await })?.await.map_err(
            |_| CoreError::Unavailable("explanation owner interrupted; look up original request identity".into()),
        )?
    }
    async fn explain_owned(
        &self,
        p: &Principal,
        card_id: &str,
        request: &ExplainRequest,
    ) -> CoreResult<CardExplanation> {
        let control = crate::OperationControl::current();
        control.checkpoint()?;
        let key = request.request_id.as_deref().unwrap();
        // 原始命令在解析可变默认值前绑定，不把当前配置写入调用身份。
        // 未指定任务时沿用原有编码，升级前的调用身份仍可重放。
        let command = match request.task {
            None => serde_json::to_vec(&(card_id, &request.question, &request.locale)),
            Some(task) => serde_json::to_vec(&(card_id, &request.question, &request.locale, task)),
        };
        let command =
            memoswish_core::ids::sha256_hex(&command.map_err(|_| CoreError::invalid("invalid explanation command"))?);
        let repo = self.content.explanation_repository();
        let existing = repo.lookup_explanation(p, key, Some(&command)).await?;
        let card = self.content.get_card(p, card_id).await?;
        validate_input(&card, request)?;
        let mut effective = request.clone();
        if effective.locale.is_none() {
            effective.locale = Some(card.language.clone());
        }
        validate_input(&card, &effective)?;
        let cfg = self.content.explanation_config();
        let profile_id = explanation_profile_id(cfg)?;
        let policy = self.external_explanation_budget()?.cloned();
        if policy.is_some() && existing.is_none() {
            self.auth.admit_privacy_purpose(p, "external_ai", None).await?;
        }
        let context = ExplanationContext {
            locale: effective.locale.clone().unwrap_or_else(|| card.language.clone()),
            model_profile: if matches!(cfg.model.as_str(), DEFAULT_AI_MODEL | "gpt-4o-mini-2024-07-18") {
                cfg.model.clone()
            } else if external_profile_supported(cfg) {
                // 配置模型可含路径或敏感值，只捕获已验证格式的配置摘要。
                profile_id.clone()
            } else {
                BUILTIN_PROVIDER.into()
            },
            prompt_version: prompt_version(request.task).into(),
            policy_version: "purpose-admission-v1".into(),
        };
        let cache_key = if request.question.is_none() {
            Some(memoswish_core::ids::sha256_hex(
                &serde_json::to_vec(&(&p.tenant_id, &p.user_id, &card.id, card.revision, &context, &profile_id))
                    .map_err(|_| CoreError::internal("invalid explanation cache identity"))?,
            ))
        } else {
            None
        };
        let mut admission = ExplanationAdmission {
            context,
            request_id: key.into(),
            command_hash: command,
            card_id: card.id.clone(),
            revision: card.revision,
            cache_key,
            profile_id,
            policy,
        };
        let record = match existing {
            Some(record) => record,
            None => {
                control.begin_acceptance()?;
                match repo.admit_explanation(p, &admission).await {
                    Ok(record) => record,
                    Err(CoreError::QuotaExceeded(_)) => {
                        admission.policy = None;
                        control.begin_acceptance()?;
                        repo.admit_explanation(p, &admission).await?
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        control.accepted();
        let attemptable = admission.policy.is_some()
            && record.configuration_id == admission.profile_id
            && record.operation.disposition == ExplainDisposition::Pending;
        if attemptable && !self.media.executes_work() {
            // API 角色不发起外部请求：交给执行角色，再在有界时间内等待原身份的结果。
            if repo.hand_off_explanation(p, key, request).await? {
                self.await_explanation_handoff(p, key, &admission.command_hash).await?;
            }
        } else if attemptable && repo.begin_explanation_attempt(p, key).await? {
            let outcome = execute_admitted_explanation_observed(
                &card,
                &effective,
                cfg,
                &record.id,
                self.content.explanation_observer(),
            )
            .await?;
            if let Some(usage) = outcome.usage {
                repo.settle_explanation(&p.tenant_id, &record.id, &ExplanationEvidence::Usage(usage)).await?;
                if let Ok(explanation) = outcome.explanation {
                    // 发布失败不撤销财务事实；返回前再读取当前授权与内容版本。
                    let _ = repo.publish_explanation(p, key, &explanation).await?;
                }
            }
        }
        let current = repo
            .lookup_explanation(p, key, Some(&admission.command_hash))
            .await?
            .ok_or_else(|| CoreError::NotFound("explanation request".into()))?;
        if current.operation.disposition == ExplainDisposition::Suppressed {
            return Err(CoreError::Forbidden("explanation publication is no longer eligible".into()));
        }
        let mut result = current.result.unwrap_or_else(|| heuristic_explain(&card, &effective));
        result.operation = Some(current.operation);
        if validate_result(&result).is_err() {
            let mut fallback = heuristic_explain(&card, &effective);
            fallback.operation = result.operation;
            result = fallback;
        }
        validate_result(&result)?;
        Ok(result)
    }
    /// 轮询原调用身份直到出现正文或进入终态；超时后返回当前回执，调用方用同一 ID 重试取回结果。
    async fn await_explanation_handoff(&self, p: &Principal, key: &str, command: &str) -> CoreResult<()> {
        let repo = self.content.explanation_repository();
        let mut deadline = tokio::time::Instant::now() + HANDOFF_WAIT;
        let mut settled = false;
        loop {
            let record = repo.lookup_explanation(p, key, Some(command)).await?;
            let waiting = match record {
                Some(record) if record.result.is_none() => match record.operation.disposition {
                    ExplainDisposition::Pending | ExplainDisposition::Unresolved => true,
                    ExplainDisposition::Settled => {
                        if !settled {
                            settled = true;
                            deadline = deadline.min(tokio::time::Instant::now() + HANDOFF_PUBLISH_GRACE);
                        }
                        true
                    }
                    _ => false,
                },
                _ => false,
            };
            if !waiting || tokio::time::Instant::now() >= deadline {
                return Ok(());
            }
            crate::OperationControl::current().checkpoint()?;
            tokio::time::sleep(HANDOFF_POLL).await;
        }
    }

    /// 执行角色领取 API 角色交接的解释：按原授权重建调用主体，经同一受理路径做唯一一次尝试。
    pub async fn execute_explanation_handoffs(&self, limit: i64) -> CoreResult<usize> {
        if !self.media.executes_work() {
            return Err(CoreError::Unavailable("explanation execution is not available in this role".into()));
        }
        let repo = self.content.explanation_repository();
        let handoffs = repo.handed_off_explanations(limit).await?;
        // 先全部受理再等待，慢供应商不会拖住同批其他交接。
        let mut tasks = Vec::with_capacity(handoffs.len());
        for handoff in handoffs {
            let services = self.clone();
            let p = handoff.authority.principal();
            if p.tenant_id != handoff.tenant_id {
                repo.withdraw_explanation_handoff(&handoff.tenant_id, &handoff.operation_id).await?;
                continue;
            }
            let request = ExplainRequest {
                request_id: Some(handoff.request_id.clone()),
                question: handoff.question.clone(),
                locale: handoff.locale.clone(),
                task: handoff.task,
            };
            let card_id = handoff.card_id.clone();
            let task = self.operations.spawn(async move { services.explain_owned(&p, &card_id, &request).await })?;
            tasks.push((handoff, task));
        }
        let mut attempted = 0;
        for (handoff, task) in tasks {
            match task.await {
                Ok(Ok(_)) => attempted += 1,
                // 凭据撤销、卡片删除或修订等确定失败不会自行恢复：撤下交接，避免占住领取页阻塞其他请求。
                Ok(Err(error)) if handoff_is_final(&error) => {
                    repo.withdraw_explanation_handoff(&handoff.tenant_id, &handoff.operation_id).await?;
                }
                // 暂时失败保留交接，下一轮重试；过期后由维护取消。
                _ => {}
            }
        }
        Ok(attempted)
    }

    pub async fn explanation_operation(&self, p: &Principal, key: &str) -> CoreResult<ExplainOperation> {
        self.content
            .explanation_repository()
            .lookup_explanation(p, key, None)
            .await?
            .map(|r| r.operation)
            .ok_or_else(|| CoreError::NotFound("explanation request".into()))
    }
    /// 有界维护仅取消尚未尝试的责任并删除过期文本，未知费用仍保留。
    pub fn recover_explanations(&self) -> CoreResult<tokio::task::JoinHandle<CoreResult<()>>> {
        if !self.media.executes_work() {
            return Err(CoreError::Unavailable("explanation recovery is not available in this role".into()));
        }
        self.recover_scheduled(memoswish_core::maintenance::TaskKind::ExplanationRecovery)
    }
}

/// 交接后不会因重试而成功的错误：授权、内容或输入已不再满足受理条件。
fn handoff_is_final(error: &CoreError) -> bool {
    matches!(
        error,
        CoreError::NotFound(_)
            | CoreError::Unauthorized(_)
            | CoreError::Forbidden(_)
            | CoreError::Invalid(_)
            | CoreError::Conflict(_)
            | CoreError::Unsupported(_)
    )
}
