use super::{Model, ModelError, Request, Turn, limiter::Group};
use crate::config::{Mode, Models};
use std::collections::BTreeMap;

pub struct Gateway<M> {
    config: Models,
    clients: BTreeMap<String, M>,
    groups: BTreeMap<String, Group>,
}

impl<M: Model + Clone> Gateway<M> {
    /// 客户端由入口注入；克隆 HTTP 适配器复用连接池，不复制服务额度。
    pub fn new(
        config: Models,
        clients: BTreeMap<String, M>,
        limits: BTreeMap<String, usize>,
    ) -> Result<Self, &'static str> {
        if matches!(config.mode, Mode::Single) && config.allowed.len() != 1 {
            return Err("单模型模式只允许一个模型");
        }
        if !config.allowed.contains(&config.default)
            || config.stages.values().any(|m| !config.allowed.contains(m))
        {
            return Err("默认或阶段模型未授权");
        }
        let mut groups = BTreeMap::new();
        for (name, limit) in limits {
            groups.insert(name, Group::new(limit)?);
        }
        for name in &config.allowed {
            let provider = config.providers.get(name).ok_or("模型缺少服务配置")?;
            if !clients.contains_key(name) || !groups.contains_key(&provider.quota_group) {
                return Err("模型客户端或服务额度组不存在");
            }
        }
        Ok(Self {
            config,
            clients,
            groups,
        })
    }

    pub fn route(&self, stage: &str) -> Route<'_, M> {
        let name = self
            .config
            .stages
            .get(stage)
            .unwrap_or(&self.config.default);
        let group = &self.config.providers[name].quota_group;
        Route {
            client: self.clients[name].clone(),
            group: &self.groups[group],
        }
    }
}

pub struct Route<'a, M> {
    client: M,
    group: &'a Group,
}

impl<M: Model + Send> Model for Route<'_, M> {
    fn billed_tokens(&self) -> Option<u64> {
        self.client.billed_tokens()
    }
    fn set_output_limit(&mut self, tokens: u64) {
        self.client.set_output_limit(tokens);
    }
    fn retry_after(&self) -> Option<std::time::Duration> {
        self.client.retry_after()
    }
    fn request_timeout(&self) -> std::time::Duration {
        self.client.request_timeout()
    }
    fn output_truncated(&self) -> bool {
        self.client.output_truncated()
    }
    fn bump_output_limit(&mut self) -> bool {
        self.client.bump_output_limit()
    }
    fn take_reasoning(&mut self) -> Option<String> {
        self.client.take_reasoning()
    }
    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        let _slot = self.group.acquire().await?;
        self.client.respond(request).await
    }
}

/// 只重发相同的模型请求。若最后一次请求有专门用途，退避后返回 None，
/// 让调用方重新装配这次请求，不重放上一轮工具，也不重置次数和截止时间。
pub(crate) async fn request(
    model: &mut impl Model,
    input: Request<'_>,
    slots: &tokio::sync::Semaphore,
    calls: &mut usize,
    max_calls: usize,
    reserve_last: bool,
) -> Option<Result<Turn, ModelError>> {
    use std::time::{Duration, SystemTime};
    use tokio::time::{sleep, timeout};
    let mut attempt = 1;
    loop {
        let result = {
            let _permit = slots.acquire().await.expect("运行时持有模型池");
            *calls += 1;
            #[cfg(feature = "console")]
            crate::kernel::monitor::phase("model");
            timeout(model.request_timeout(), model.respond(input))
                .await
                .unwrap_or(Err(ModelError::Timeout))
        };
        #[cfg(feature = "console")]
        crate::kernel::monitor::phase("ready");
        if attempt == 6
            || *calls >= max_calls
            || !matches!(
                result,
                Err(ModelError::RateLimited | ModelError::Unavailable | ModelError::Transport)
            )
        {
            return Some(result);
        }
        let jitter = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos()
            % 50;
        let delay = Duration::from_millis((400u64 << (attempt - 1)) + u64::from(jitter));
        #[cfg(feature = "console")]
        crate::kernel::monitor::phase("backoff");
        sleep(delay.max(model.retry_after().unwrap_or_default())).await;
        if reserve_last && *calls + 1 == max_calls {
            return None;
        }
        #[cfg(feature = "console")]
        crate::kernel::monitor::phase("queued");
        attempt += 1;
    }
}
