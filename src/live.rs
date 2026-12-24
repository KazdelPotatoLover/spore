//! 命令行和本地工作台共用的单题装配。配置只读，每题独立创建会话与工具。
use crate::{
    agent::{Agent, State, Task},
    config::read_config,
    kernel::runtime::Runtime,
    llm::{
        Model,
        openai::{OpenAi, ResponseIssue},
    },
    tool::{Tools, registry::Registry},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// 只包含候选回答、固定错误分类和已确认的计数，不返回请求或工具原文。
pub struct Report {
    pub answer: Result<String, String>,
    pub issue: Option<ResponseIssue>,
    pub model_calls: usize,
    pub reads: usize,
    pub confirmed_tokens: u64,
    pub unreported_calls: usize,
}

/// 工作台的本地上界，不放宽单题 TOML 或启动时授予的额度。
#[cfg(feature = "console")]
pub const WORKBENCH_MAX_OUTPUT: u64 = 16_384;

/// 只允许工作台逐轮选择，不通过单题 TOML 改变命令行或比赛策略。
#[cfg(feature = "console")]
#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkbenchMode {
    #[default]
    Daily,
    Deep,
}

#[cfg(feature = "console")]
#[derive(Clone, Copy)]
struct Workbench {
    mode: WorkbenchMode,
    read_bytes: usize,
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[cfg(feature = "console")]
    #[serde(skip)]
    workbench: Option<Workbench>,
    endpoint: String,
    model: String,
    workspace: PathBuf,
    #[serde(default = "read_only")]
    tools: Vec<String>,
    max_calls: usize,
    max_output_tokens: u64,
}

fn read_only() -> Vec<String> {
    vec!["read_text".into()]
}

impl Config {
    /// 本地工作台已确认的单次装配；仍复用原有工具与额度检查。
    #[cfg(feature = "console")]
    pub fn workbench(
        endpoint: &str,
        model: &str,
        workspace: PathBuf,
        tools: Vec<String>,
        calls: usize,
        output: u64,
    ) -> Result<Self, &'static str> {
        if !(1..=24).contains(&calls)
            || !(1..=WORKBENCH_MAX_OUTPUT).contains(&output)
            || tools
                .iter()
                .any(|t| !matches!(t.as_str(), "find" | "read_text"))
        {
            return Err("工作台工具或预算无效");
        }
        Self {
            workbench: None,
            endpoint: endpoint.into(),
            model: model.into(),
            workspace,
            tools,
            max_calls: calls,
            max_output_tokens: output,
        }
        .with_workbench_settings(WorkbenchMode::Daily, None)
    }

    #[cfg(feature = "console")]
    pub fn with_workbench_settings(
        mut self,
        mode: WorkbenchMode,
        read_kib: Option<usize>,
    ) -> Result<Self, &'static str> {
        let kib = read_kib.unwrap_or(4);
        if !matches!(kib, 1 | 2 | 4) {
            return Err("文本单页上限只能是 1、2 或 4 KiB");
        }
        self.workbench = Some(Workbench {
            mode,
            read_bytes: kib * 1024,
        });
        Ok(self)
    }

    /// 在工作台保存本轮之前和内核实际派发之前执行同一份预算检查。
    pub fn main_calls(&self, reviewers: usize) -> Result<usize, &'static str> {
        if reviewers > 3 || (reviewers != 0 && self.max_calls < reviewers + 3) {
            return Err("每个子任务预留一次请求，主任务至少需要三次");
        }
        let main_calls = self.max_calls - reviewers;
        #[cfg(feature = "console")]
        if main_calls < 3
            && self
                .workbench
                .is_some_and(|w| w.mode == WorkbenchMode::Deep)
        {
            return Err("深度任务需为主任务保留至少三次请求");
        }
        Ok(main_calls)
    }

    pub fn load(path: &Path) -> Result<Self, &'static str> {
        let mut config: Config = toml::from_str(&read_config(path)?).map_err(
            |_| "检查单题配置字段 endpoint、model、workspace、tools、max_calls、max_output_tokens",
        )?;
        if !(1..=24).contains(&config.max_calls) || !(1..=2048).contains(&config.max_output_tokens)
        {
            return Err("max_calls 范围 1–24，max_output_tokens 范围 1–2048");
        }
        let root = path.with_file_name(&config.workspace);
        if config.workspace.as_os_str().is_empty() || !root.is_dir() {
            return Err("请单独指定可向模型提供内容的工作目录");
        }
        config.workspace = root.canonicalize().map_err(|_| "无法打开单题工作目录")?;
        let allowed = |name: &str| config.tools.iter().any(|n| n == name);
        let tools =
            Registry::new(&config.workspace, &allowed).map_err(|_| "无法打开单题工作目录")?;
        if config.tools.len() != tools.definitions().len() {
            return Err("tools 包含重复或未注册的工具名");
        }
        Ok(config)
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }
    pub fn tools(&self) -> &[String] {
        &self.tools
    }
    pub fn model(&self) -> &str {
        &self.model
    }
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
    pub fn limits(&self) -> (usize, u64) {
        (self.max_calls, self.max_output_tokens)
    }
    pub fn client(&self) -> Result<OpenAi, &'static str> {
        OpenAi::new(&self.endpoint, &self.model).map_err(|_| "无法初始化模型客户端")
    }

    /// 每轮可以收紧启动时的授权和预算，但不能扩权。
    pub fn restricted(
        &self,
        tools: &[String],
        calls: usize,
        output: u64,
    ) -> Result<Self, &'static str> {
        if !(1..=self.max_calls).contains(&calls) || !(1..=self.max_output_tokens).contains(&output)
        {
            return Err("请求次数或输出上限超过配置授权");
        }
        if tools
            .iter()
            .enumerate()
            .any(|(i, t)| !self.tools.contains(t) || tools[..i].contains(t))
        {
            return Err("工具重复或未授权");
        }
        Ok(Self {
            tools: tools.to_vec(),
            max_calls: calls,
            max_output_tokens: output,
            ..self.clone()
        })
    }

    /// 用新客户端或未执行过请求的客户端副本运行一题。报告统计主任务，
    /// 显式启用的子任务用量由运行时按实际回执汇总。
    pub async fn run(
        &self,
        rt: &Arc<Runtime>,
        mut model: OpenAi,
        goal: &str,
        expected: Option<&str>,
        dialogue: &[(&str, &str)],
        reviewers: usize,
    ) -> Result<Report, &'static str> {
        let main_calls = self.main_calls(reviewers)?;
        if goal.trim().is_empty() {
            return Err("任务目标须为非空文本");
        }
        if model.confirmed_usage().0 != 0 {
            return Err("单题需要独立的模型用量计数");
        }
        if !self.workspace.is_dir()
            || self.workspace.canonicalize().ok().as_ref() != Some(&self.workspace)
        {
            return Err("单题工作目录已改变，请检查后重新启动");
        }
        let allowed = |name: &str| self.tools.iter().any(|n| n == name);
        let tools = Registry::new(&self.workspace, &allowed).map_err(|_| "无法打开单题工作目录")?;
        model.set_output_limit(self.max_output_tokens);
        let task = Task {
            id: "single".into(),
            goal: goal.into(),
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut agent = Agent::new(&task, main_calls, deadline).with_dialogue(dialogue);
        #[cfg(feature = "console")]
        let tools = if let Some(workbench) = self.workbench {
            let mut tools = tools.project_privacy(true);
            tools.set_read_page_limit(workbench.read_bytes);
            model.cap_adaptation(self.max_output_tokens);
            // 为 UTF-8 长回答预留字节空间，实际 Token 上限仍由请求字段指定。
            agent.set_answer_limit(self.max_output_tokens as usize * 4);
            match workbench.mode {
                WorkbenchMode::Daily => agent.set_truncation_retries(1),
                WorkbenchMode::Deep => {
                    agent.set_truncation_retries(2);
                    let initial = self.max_output_tokens.div_ceil(2).max(1024);
                    model.set_output_limit(self.max_output_tokens.min(initial));
                    let wave_calls = main_calls.div_ceil(2).min(8);
                    agent.track_progress(std::num::NonZeroUsize::new(wave_calls));
                }
            }
            tools
        } else {
            tools
        };
        let validate = |s: &str| expected.is_none_or(|answer| s.trim() == answer);
        let reads = if reviewers == 0 {
            let mut tools = tools;
            rt.run(&mut agent, &mut model, &mut tools, validate)
                .await
                .map_err(|_| "单题未取得运行名额")?;
            tools.reads()
        } else {
            use crate::agent::delegation::{Book, Family, Limits};
            // 一层只读复核：不继承文件、对话、控制工具。每个子任务只准一次请求。
            let child = model.clone();
            let book = Book::new(
                &task.id,
                Limits {
                    tokens: reviewers as u64 * 16384,
                    spent: 0,
                    in_flight: 0,
                    active: reviewers,
                    total: reviewers,
                    deadline,
                    permissions: vec![],
                },
            )
            .map_err(|_| "子任务预算无效")?;
            let mut family =
                Family::new(rt.clone(), book, tools, move |_| (child.clone(), NoTools))
                    .and_then(|f| f.with_child_limits(1, self.max_output_tokens))
                    .map_err(|_| "子任务装配失败")?;
            rt.run(&mut agent, &mut model, &mut family, validate)
                .await
                .map_err(|_| "单题未取得运行名额")?;
            family.base().reads()
        };
        let (reported, tokens) = model.confirmed_usage();
        let calls = agent.model_calls();
        let answer = match agent.state() {
            State::Completed(text) => Ok(text.clone()),
            State::Stopped(reason) => Err(format!("{reason:?}")),
            _ => return Err("单题未结束"),
        };
        Ok(Report {
            answer,
            issue: model.response_issue(),
            model_calls: calls,
            reads,
            confirmed_tokens: tokens,
            unreported_calls: calls - reported,
        })
    }
}

struct NoTools;
impl Tools for NoTools {
    fn definitions(&self) -> &[crate::tool::ToolSpec] {
        &[]
    }
    async fn invoke(&self, c: &crate::tool::ToolCall) -> crate::tool::ToolResult {
        crate::tool::ToolResult {
            call_id: c.id.clone(),
            outcome: Err(crate::tool::ToolError::Denied),
        }
    }
}
