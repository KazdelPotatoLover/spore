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
        // 本机回环永不接收线上凭证。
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
