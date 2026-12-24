use reqwest::Url;
use spore::{live::Config, llm::openai::OpenAi};
use std::{path::Path, sync::Arc};

#[derive(Clone)]
pub struct Profile {
    pub config: Arc<Config>,
    pub client: Option<OpenAi>,
    pub local: bool,
}

impl Profile {
    pub fn open(path: &Path) -> Result<Self, &'static str> {
        let config = Config::load(path)?;
        let url = Url::parse(config.endpoint()).map_err(|_| "模型端点无效")?;
        let local = url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
        if !(local || url.scheme() == "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || config.model().trim().is_empty()
        {
            return Err("请使用可信的 HTTPS 模型端点和非空模型名，端点中不能含认证信息或查询参数");
        }
        let root = config.workspace();
        if root.parent().is_none()
            || std::env::current_dir().is_ok_and(|cwd| cwd.starts_with(root))
            || root.join(".git").exists()
            || std::env::home_dir().as_deref() == Some(root)
        {
            return Err("不能授权整个仓库、主目录或工作台所在目录，请选择独立资料目录");
        }
        Self::connect(config, local)
    }

    pub fn connect(config: Config, local: bool) -> Result<Self, &'static str> {
        // 本机回环绝不继承终端的线上凭证。
        let client = if local {
            Some(config.client()?)
        } else if let Ok(key) = std::env::var("SPORE_API_KEY")
            && !key.is_empty()
        {
            Some(
                config
                    .client()?
                    .with_api_key(&key)
                    .map_err(|_| "请检查 SPORE_API_KEY 格式")?,
            )
        } else {
            None
        };
        Ok(Self {
            config: Arc::new(config),
            client,
            local,
        })
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ModelQuery {
    pub ticket: String,
    endpoint: String,
    api_key: String,
}

// 仅在用户点击获取模型时请求同一服务的 /models，不读取环境变量或已保存的客户端。
pub(super) async fn list_models(query: ModelQuery) -> Result<Vec<String>, &'static str> {
    const LIMIT: usize = 512 * 1024;
    const UNAVAILABLE: &str = "无法获取模型列表，请检查地址或手动填写模型 ID";
    let mut url = super::catalog::endpoint_url(&query.endpoint)?;
    super::catalog::validate_key(&query.api_key, &query.endpoint)?;
    let path = url.path().trim_end_matches('/');
    let messages = path.ends_with("/messages");
    let prefix = path
        .strip_suffix("/chat/completions")
        .or_else(|| path.strip_suffix("/responses"))
        .or_else(|| path.strip_suffix("/messages"))
        .ok_or(UNAVAILABLE)?;
    url.set_path(&format!("{prefix}/models"));
    let mut req = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|_| UNAVAILABLE)?
        .get(url);
    if messages {
        req = req.header("anthropic-version", spore::llm::openai::MESSAGES_VERSION);
        if !query.api_key.is_empty() {
            let mut key =
                reqwest::header::HeaderValue::from_str(&query.api_key).map_err(|_| UNAVAILABLE)?;
            key.set_sensitive(true);
            req = req.header("x-api-key", key);
        }
    } else if !query.api_key.is_empty() {
        req = req.bearer_auth(&query.api_key);
    }
    let mut response = req.send().await.map_err(|_| UNAVAILABLE)?;
    if matches!(response.status().as_u16(), 401 | 403) {
        return Err("服务拒绝访问，请检查 API 地址和 API Key");
    }
    if !response.status().is_success()
        || response.content_length().is_some_and(|n| n > LIMIT as u64)
    {
        return Err(UNAVAILABLE);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
        if bytes.len() + chunk.len() > LIMIT {
            return Err(UNAVAILABLE);
        }
        bytes.extend_from_slice(&chunk);
    }
    let data: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
    let mut ids: Vec<_> = data["data"]
        .as_array()
        .ok_or(UNAVAILABLE)?
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .filter(|id| {
            !id.trim().is_empty()
                && id.len() <= 192
                && !id.chars().any(char::is_control)
                && (query.api_key.is_empty() || !id.contains(&query.api_key))
        })
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err(UNAVAILABLE);
    }
    Ok(ids)
}

pub fn load(trusted: &mut Vec<String>) -> Result<Vec<Profile>, &'static str> {
    let mut profiles = Vec::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(flag) = args.next() {
        let usage = "用法：console [--config 单题配置文件] [--endpoint 可信的完整 HTTPS 地址]（各最多 16 份）";
        if flag == "--endpoint" && trusted.len() < 16 {
            let address = args
                .next()
                .and_then(|a| a.into_string().ok())
                .ok_or(usage)?;
            let u = Url::parse(&address).map_err(|_| usage)?;
            if u.scheme() != "https"
                || !u.username().is_empty()
                || u.password().is_some()
                || u.query().is_some()
                || u.fragment().is_some()
            {
                return Err(usage);
            }
            trusted.push(address);
            continue;
        }
        if flag != "--config" || profiles.len() >= 16 {
            return Err(usage);
        }
        let path = args.next().ok_or(usage)?;
        profiles.push(Profile::open(Path::new(&path))?);
    }
    Ok(profiles)
}

#[test]
fn limits_and_workspace_are_checked_before_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("single.toml");
    let check = |endpoint: &str, root: &str, calls: usize| {
        std::fs::write(&path,format!("endpoint='{endpoint}'\nmodel='test'\nworkspace='{root}'\nmax_calls={calls}\nmax_output_tokens=32")).unwrap();
        Profile::open(&path)
    };
    let local = "http://127.0.0.1:8000/";
    assert!(check(local, "/", 1).is_err());
    assert!(check(local, ".", 25).is_err());
    assert!(check("http://example.invalid/", ".", 1).is_err());
    assert!(check("https://example.invalid/?extra=1", ".", 1).is_err());
    let test = check(local, ".", 1).unwrap();
    assert!(test.local && test.client.is_some());
    assert_eq!(test.config.tools(), ["read_text"]);
    assert!(test.config.restricted(&["find".into()], 1, 32).is_err());
    assert!(test.config.restricted(&[], 2, 32).is_err());
    assert!(test.config.restricted(&[], 1, 33).is_err());
    assert!(
        test.config
            .restricted(&[], 1, 16)
            .unwrap()
            .tools()
            .is_empty()
    );
}
