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
    async fn respond(&mut self, request: Request<'_>) -> Result<Turn, ModelError> {
        let _slot = self.group.acquire().await?;
        self.client.respond(request).await
    }
}
