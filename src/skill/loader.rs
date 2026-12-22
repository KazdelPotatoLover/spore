//! 只读取部署时受信、运行期只读的技能目录。加载资源不会执行脚本。
use serde::Deserialize;
use std::fs::File;
use std::io::{self, BufRead, BufReader, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

const HEADER: u64 = 16 * 1024;
const CONTENT: u64 = 64 * 1024;

#[derive(Deserialize)]
struct Metadata {
    name: String,
    description: String,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extension {
    permissions: Option<Vec<String>>,
}

pub struct Skill {
    root: PathBuf,
    pub name: String,
    pub description: String,
}

pub struct ActiveSkill<'a> {
    pub skill: &'a Skill,
    pub instructions: String,
    permissions: Vec<String>,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, reason)
}

fn open(root: &Path, relative: &Path) -> io::Result<File> {
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid("资源路径越界"));
    }
    let path = root.join(relative).canonicalize()?;
    if !path.starts_with(root) || !path.is_file() {
        return Err(invalid("只能读取技能包内普通文件"));
    }
    File::open(path)
}

fn bounded(reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid("技能文件过大"));
    }
    Ok(bytes)
}

fn entry(root: &Path) -> io::Result<(Metadata, BufReader<File>)> {
    let mut input = BufReader::new(open(root, Path::new("SKILL.md"))?);
    let mut lines = input.by_ref().take(HEADER).lines();
    if lines.next().transpose()?.as_deref() != Some("---") {
        return Err(invalid("缺少 YAML 头"));
    }
    let mut yaml = String::new();
    for line in lines {
        let line = line?;
        if line == "---" {
            let header = yaml_serde::from_str(&yaml).map_err(|_| invalid("技能元数据无效"))?;
            return Ok((header, input));
        }
        yaml.push_str(&line);
        yaml.push('\n');
    }
    Err(invalid("技能头未结束或超过上限"))
}

impl Skill {
    pub fn discover(dir: &Path) -> io::Result<Self> {
        if dir.symlink_metadata()?.is_symlink() {
            return Err(invalid("技能目录不能是符号链接"));
        }
        let root = dir.canonicalize()?;
        let (Metadata { name, description }, _) = entry(&root)?;
        if root.file_name() != Some(name.as_ref())
            || !(1..=64).contains(&name.len())
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || name.starts_with('-')
            || name.ends_with('-')
            || name.contains("--")
            || description.trim().is_empty()
            || description.chars().count() > 1024
        {
            return Err(invalid("技能名称、目录或描述不符合规范"));
        }
        Ok(Self {
            root,
            name,
            description,
        })
    }

    pub fn activate(&self, granted: &[&str]) -> io::Result<ActiveSkill<'_>> {
        let (header, body) = entry(&self.root)?;
        if header.name != self.name || header.description != self.description {
            return Err(invalid("技能索引已过期"));
        }
        let ext = match self.root.join("skill.toml").symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => Extension::default(),
            Err(e) => return Err(e),
            Ok(_) => {
                let bytes = bounded(open(&self.root, Path::new("skill.toml"))?, HEADER)?;
                toml::from_slice(&bytes).map_err(|_| invalid("skill.toml 无效"))?
            }
        };
        let permissions = granted
            .iter()
            .map(|p| p.to_string())
            .filter(|p| ext.permissions.as_ref().is_none_or(|list| list.contains(p)))
            .collect();
        let instructions = String::from_utf8(bounded(body, CONTENT)?)
            .map_err(|_| invalid("技能正文不是 UTF-8"))?;
        Ok(ActiveSkill {
            skill: self,
            instructions,
            permissions,
        })
    }
}

impl ActiveSkill<'_> {
    /// 激活后的新授权不能自动加入；撤销的授权即时失效。
    pub fn allows(&self, permission: &str, current: &[&str]) -> bool {
        current.contains(&permission) && self.permissions.iter().any(|p| p == permission)
    }

    pub fn resource(&self, path: &str) -> io::Result<Vec<u8>> {
        let path = Path::new(path);
        if !["references", "assets", "scripts"]
            .iter()
            .any(|dir| path.starts_with(dir))
        {
            return Err(invalid("不在技能资源目录"));
        }
        bounded(open(&self.skill.root, path)?, CONTENT)
    }
}
