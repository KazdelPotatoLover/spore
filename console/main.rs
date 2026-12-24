//! 独立的本机工作台；不由 spore 二进制引用。
mod catalog;
mod drill;
mod folders;
mod metrics;
mod profile;
mod store;
mod web;
mod work;

use std::{collections::VecDeque, io, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{Notify, Semaphore, watch},
};

#[derive(Default)]
struct Replay {
    frames: VecDeque<Arc<str>>,
    sequence: usize,
    finished: bool,
}

struct Session {
    trusted: Vec<String>,
    bench: Arc<std::sync::Mutex<work::Bench>>,
    profiles: Vec<profile::Profile>,
    host: String,
    cookie: String,
    first_view: Notify,
    replay: watch::Sender<Replay>,
}

fn nonce() -> String {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).expect("无法初始化本地会话");
    format!("{:032x}", u128::from_ne_bytes(bytes))
}

impl Session {
    fn new(host: String) -> Self {
        Self {
            trusted: vec![],
            bench: work::Bench::new(),
            profiles: Vec::new(),
            cookie: format!("spore_{}={}", host.replace(':', "_"), nonce()),
            host,
            first_view: Notify::new(),
            replay: watch::channel(Replay::default()).0,
        }
    }

    async fn record(&self) {
        self.first_view.notified().await;
        let rt = drill::runtime();
        let mut run = std::pin::pin!(drill::run(&rt));
        let mut interval = tokio::time::interval(Duration::from_millis(500));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let finished = tokio::select! {
                biased;
                _ = &mut run => true,
                _ = interval.tick() => false,
            };
            let frame = serde_json::json!({
                "state":rt.monitor.snapshot(), "finished":finished,
                "questions":drill::QUESTIONS, "agents":drill::AGENTS, "models":drill::MODELS,
            });
            self.replay.send_modify(|replay| {
                replay.sequence += 1;
                if replay.frames.len() == 96 {
                    replay.frames.pop_front();
                }
                replay
                    .frames
                    .push_back(format!("id: {}\ndata: {frame}\n\n", replay.sequence).into());
                replay.finished = finished;
            });
            if finished {
                break;
            }
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let local = std::net::Ipv4Addr::LOCALHOST;
    let listener = match TcpListener::bind((local, 7878)).await {
        Ok(listener) => listener,
        Err(e) if e.kind() == io::ErrorKind::AddrInUse => {
            eprintln!("7878 已占用，请使用本次启动打印的地址。");
            TcpListener::bind((local, 0)).await?
        }
        Err(e) => return Err(e),
    };
    let mut session = Session::new(listener.local_addr()?.to_string());
    session.profiles = profile::load(&mut session.trusted).map_err(io::Error::other)?;
    let data = std::env::var_os("SPORE_DATA_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::home_dir().map(|h| h.join(".local/share/spore")))
        .ok_or_else(|| io::Error::other("请指定 SPORE_DATA_DIR"))?;
    let db = store::Store::open(&data).map_err(io::Error::other)?;
    session
        .bench
        .lock()
        .unwrap()
        .restore(db, &session.profiles)
        .map_err(io::Error::other)?;
    println!("Spore 本地工作台：http://{}/ （Ctrl+C 退出）", session.host);
    let session = Arc::new(session);
    let clients = Arc::new(Semaphore::new(16));
    let recorder = session.clone();
    tokio::spawn(async move { recorder.record().await });
    loop {
        let (socket, _) = listener.accept().await?;
        let Ok(permit) = clients.clone().try_acquire_owned() else {
            continue;
        };
        let session = session.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let _ = web::handle(socket, &session).await;
        });
    }
}
