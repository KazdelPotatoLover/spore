//! 独立的本机工作台；不由 spore 二进制引用。
pub mod catalog;
pub mod drill;
pub mod profile;
pub mod store;
pub mod work;

use std::sync::Arc;

pub struct Session {
    trusted: Vec<String>,
    bench: Arc<std::sync::Mutex<work::Bench>>,
    profiles: Vec<profile::Profile>,
}

fn nonce() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("无法初始化本地会话");
    format!("{:032x}", u128::from_ne_bytes(bytes))
}

impl Session {
    fn new() -> Self {
        Self {
            trusted: vec![],
            bench: work::Bench::new(),
            profiles: Vec::new(),
        }
    }
}
