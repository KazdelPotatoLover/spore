use super::{ToolError, resolve};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Find {
    #[serde(default)]
    path: PathBuf,
    pattern: Option<String>,
    content: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}

fn default_limit() -> usize {
    8
}

struct Scan<'a> {
    project: bool,
    root: &'a Path,
    query: &'a Find,
    remaining: usize,
    scan_bytes: usize,
    path_bytes: usize,
    matches: Vec<Value>,
    truncated: bool,
}

impl Find {
    pub(crate) fn run(self, root: &Path, project: bool) -> Result<Value, ToolError> {
        if !(1..=16).contains(&self.limit)
            || [&self.pattern, &self.content]
                .into_iter()
                .flatten()
                .any(|s| s.is_empty() || s.len() > 128)
        {
            return Err(ToolError::InvalidArguments);
        }
        let dir = resolve(root, &self.path, project)?;
        let mut scan = Scan {
            project,
            root,
            query: &self,
            remaining: 256,
            scan_bytes: 1 << 20,
            path_bytes: 1024,
            matches: Vec::new(),
            truncated: false,
        };
        scan.visit(&dir, 0).map_err(|_| ToolError::Io)?;
        scan.matches
            .sort_unstable_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        let mut output = json!({"truncated":scan.truncated});
        output["matches"] = Value::Array(scan.matches);
        Ok(output)
    }
}

impl Scan<'_> {
    // 直接遍历目录迭代器，不收集整棵树；只在有筛选条件时下探。
    fn visit(&mut self, dir: &Path, depth: usize) -> std::io::Result<()> {
        let q = self.query;
        for entry in fs::read_dir(dir)? {
            if self.remaining == 0 {
                self.truncated = true;
                break;
            }
            self.remaining -= 1;
            let entry = entry?;
            let kind = entry.file_type()?;
            if !kind.is_file() && !kind.is_dir() {
                continue;
            }
            let path = entry.path();
            if self.project && super::private(Path::new(&entry.file_name())) {
                continue;
            }
            if kind.is_dir() && (q.pattern.is_some() || q.content.is_some()) {
                if depth < 4 {
                    self.visit(&path, depth + 1)?;
                } else {
                    self.truncated = true;
                }
                if q.content.is_some() {
                    continue;
                }
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                self.truncated = true;
                continue;
            };
            if q.pattern.as_ref().is_some_and(|p| !name.contains(p)) {
                continue;
            }
            let offset = if let Some(needle) = &q.content {
                let Some(at) = self.locate(&path, needle.as_bytes())? else {
                    continue;
                };
                Some(at)
            } else {
                None
            };
            let Some(relative) = path.strip_prefix(self.root).ok().and_then(Path::to_str) else {
                self.truncated = true;
                continue;
            };
            // 即使路径中的每个字节都转义为六字节，整个结果也在 8 KiB 内。
            if self.matches.len() == q.limit || relative.len() > self.path_bytes {
                self.truncated = true;
                self.remaining = 0;
                break;
            }
            self.path_bytes -= relative.len();
            let mut item = json!({"path":relative,"kind":if kind.is_dir(){"dir"}else{"file"}});
            if let Some(at) = offset {
                item["offset"] = Value::from(at);
            }
            self.matches.push(item);
        }
        Ok(())
    }

    // 扫描预算由本次查询的所有文件共享；只保留可能跨块命中的尾部。
    fn locate(&mut self, path: &Path, needle: &[u8]) -> io::Result<Option<usize>> {
        let mut file = fs::File::open(path)?;
        let mut buf = [0u8; 4096];
        let (mut offset, mut carry) = (0, 0);
        while self.scan_bytes > 0 {
            let end = buf.len().min(carry + self.scan_bytes);
            let n = file.read(&mut buf[carry..end])?;
            if n == 0 {
                return Ok(None);
            }
            self.scan_bytes -= n;
            let used = carry + n;
            if let Some(i) = buf[..used].windows(needle.len()).position(|w| w == needle) {
                return Ok(Some(offset + i));
            }
            carry = used.min(needle.len() - 1);
            buf.copy_within(used - carry..used, 0);
            offset += used - carry;
        }
        if file.metadata()?.len() > (offset + carry) as u64 {
            self.truncated = true;
            self.remaining = 0;
        }
        Ok(None)
    }
}
