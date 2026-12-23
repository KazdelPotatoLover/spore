//! Spore 任务执行库：共享 Agent 循环、模型与工具接口，支持离线验收和显式在线单题。

pub mod agent;
pub mod competition;
pub mod config;
pub mod environment;
pub mod error;
pub mod kernel;
pub mod live;
pub mod llm;
pub mod observer;
pub mod resource;
pub mod skill;
pub mod storage;
pub mod task;
pub mod tool;
