//! 可保存的是路由说明，不是凭证。模型地址的信任只来自本次启动。
use super::{nonce, profile::Profile};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub id: usize,
    pub name: String,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    pub calls: usize,
    pub output: u64,
    pub enabled: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub model: usize,
    pub tools: Vec<String>,
    pub created: u64,
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub models: Vec<Model>,
    pub projects: Vec<Project>,
    pub default: usize,
    next: usize,
    imported: Vec<(String, String)>,
}
fn label(s: &str) -> bool {
    !s.trim().is_empty() && s.len() <= 192 && !s.chars().any(char::is_control)
}
impl Catalog {
    pub fn import(&mut self, profiles: &[Profile]) -> Result<(), &'static str> {
        for p in profiles {
            let c = &p.config;
            let key = (c.endpoint().to_owned(), c.model().to_owned());
            if self.imported.contains(&key) {
                continue;
            }
            if !self
                .models
                .iter()
                .any(|m| m.endpoint == key.0 && m.model == key.1)
            {
                let (calls, output) = c.limits();
                let provider = reqwest::Url::parse(c.endpoint())
                    .unwrap()
                    .host_str()
                    .unwrap_or_default()
                    .into();
                self.save_model(
                    Model {
                        id: 0,
                        name: key.1.clone(),
                        provider,
                        model: key.1.clone(),
                        endpoint: key.0.clone(),
                        calls,
                        output,
                        enabled: true,
                    },
                    self.default == 0,
                )?;
            }
            self.imported.push(key);
        }
        Ok(())
    }
    pub fn save_model(&mut self, mut model: Model, preferred: bool) -> Result<(), &'static str> {
        let u = reqwest::Url::parse(&model.endpoint).map_err(|_| "请填写完整模型地址")?;
        if !(u.scheme() == "https" || (u.scheme() == "http" && u.host_str() == Some("127.0.0.1")))
            || !u.username().is_empty()
            || u.password().is_some()
            || u.fragment().is_some()
            || u.query().is_some()
            || model.endpoint.len() > 1024
            || model.endpoint.chars().any(char::is_whitespace)
        {
            return Err("仅支持无凭证、无查询参数的 HTTPS 地址或本机回环地址");
        }
        if !label(&model.name)
            || !label(&model.model)
            || !label(&model.provider)
            || !(1..=24).contains(&model.calls)
            || !(1..=2048).contains(&model.output)
        {
            return Err("请检查模型名称、服务商和调用上限");
        }
        if self
            .models
            .iter()
            .any(|m| m.id != model.id && m.model == model.model && m.endpoint == model.endpoint)
        {
            return Err("该模型已经存在");
        }
        if model.id == 0 {
            if self.models.len() >= 32 {
                return Err("最多保存 32 个模型");
            }
            self.next += 1;
            model.id = self.next;
        } else if !self.models.iter().any(|m| m.id == model.id) {
            return Err("模型不存在");
        }
        if preferred && model.enabled {
            self.default = model.id;
        }
        if (!preferred || !model.enabled) && self.default == model.id {
            self.default = 0;
        }
        self.models.retain(|m| m.id != model.id);
        self.models.push(model);
        Ok(())
    }
}

pub fn directory(path: &Path, db: &Path) -> Result<PathBuf, &'static str> {
    let root = path
        .canonicalize()
        .map_err(|_| "目录不可访问，请指定本机服务可读取的绝对路径")?;
    let parts = root.components().count();
    let home = std::env::home_dir();
    let user_dir = home
        .as_ref()
        .is_some_and(|h| root.starts_with(h) && h != &root);
    let segments: Vec<_> = root
        .iter()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .collect();
    let win = root.starts_with("/mnt")
        && parts >= 4
        && segments[2].len() == 1
        && segments[2].as_bytes()[0].is_ascii_alphabetic()
        && !matches!(
            segments[3].as_str(),
            "windows" | "programdata" | "program files" | "program files (x86)"
        )
        && !(segments[3] == "users" && parts <= 5)
        && !segments.iter().any(|s| s == "appdata");
    if !path.is_absolute()
        || !root.is_dir()
        || !(user_dir || win || (root.starts_with("/tmp") && parts >= 3))
        || root.starts_with(db)
        || db.starts_with(&root)
        || root.join(".git").exists()
        || root.join(".env").exists()
        || root.iter().any(|p| p.to_string_lossy().starts_with('.'))
        || std::env::current_dir().is_ok_and(|cwd| cwd.starts_with(&root))
    {
        return Err(
            "请选择独立可外发的资料目录，不能使用主目录、系统路径、凭证目录、仓库根或资料库",
        );
    }
    std::fs::read_dir(&root).map_err(|_| "目录不可读取")?;
    Ok(root)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    SaveModel {
        model: Model,
        preferred: bool,
    },
    RemoveModel {
        id: usize,
    },
    SaveProject {
        id: String,
        name: String,
        path: PathBuf,
        model: usize,
        tools: Vec<String>,
        authorized: bool,
    },
    RemoveProject {
        id: String,
    },
}
impl Catalog {
    pub fn edit(&mut self, change: Change, db: &Path) -> Result<(), &'static str> {
        match change {
            Change::SaveModel { model, preferred } => self.save_model(model, preferred)?,
            Change::RemoveModel { id } => {
                self.models.retain(|m| m.id != id);
                if id == self.default {
                    self.default = 0;
                }
                for p in &mut self.projects {
                    if p.model == id {
                        p.model = 0;
                    }
                }
            }
            Change::SaveProject {
                id,
                mut name,
                path,
                model,
                tools,
                authorized,
            } => {
                if !authorized
                    || !tools
                        .iter()
                        .all(|t| matches!(t.as_str(), "read_text" | "find"))
                    || tools.len() > 2
                    || (tools.len() == 2 && tools[0] == tools[1])
                {
                    return Err("请确认目录的只读授权范围");
                }
                if model != 0 && !self.models.iter().any(|m| m.id == model) {
                    return Err("默认模型不存在");
                }
                let root = directory(&path, db)?;
                if name.trim().is_empty() {
                    name = root.file_name().unwrap().to_string_lossy().into_owned();
                }
                if !label(&name) {
                    return Err("请检查项目名称");
                }
                if self.projects.iter().any(|p| p.path == root && p.id != id) {
                    return Err("此目录已有项目，请从左侧打开");
                }
                if id.is_empty() {
                    if self.projects.len() >= 64 {
                        return Err("最多 64 个项目");
                    }
                    let created = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    self.projects.insert(
                        0,
                        Project {
                            id: nonce(),
                            name,
                            path: root,
                            model,
                            tools,
                            created,
                        },
                    );
                } else {
                    let p = self
                        .projects
                        .iter_mut()
                        .find(|p| p.id == id)
                        .ok_or("项目不存在")?;
                    if p.path != root {
                        return Err("为避免混用历史，更换目录请新建项目");
                    }
                    p.name = name;
                    p.model = model;
                    p.tools = tools;
                }
            }
            Change::RemoveProject { id } => self.projects.retain(|p| p.id != id),
        }
        Ok(())
    }
}

#[test]
fn reject_broad_or_private_paths() {
    let dir = tempfile::Builder::new().prefix("spore").tempdir().unwrap();
    let db = dir.path().join("db");
    let files = dir.path().join("files");
    std::fs::create_dir(&files).unwrap();
    assert!(directory(dir.path(), &db).is_err());
    assert!(directory(&files, &db).is_ok());
    std::fs::write(files.join(".env"), []).unwrap();
    assert!(directory(&files, &db).is_err());
    assert!(directory(Path::new("/"), &db).is_err());
}
