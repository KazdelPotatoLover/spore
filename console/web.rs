use super::{Session, metrics};
use std::{io, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(3);
const COMMON: &str = "Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\n";

enum Route {
    Page,
    Style,
    Logo(&'static str),
    Script(&'static str),
    Events,
    State,
    Chats(String),
    Submit(usize, &'static str),
    Folders(Vec<u8>),
    Models(Vec<u8>),
    ModelTest(Vec<u8>),
    Search(Vec<u8>),
    Control(Vec<u8>),
    Run(Vec<u8>),
    Denied,
}

fn route(request: &httparse::Request<'_, '_>, session: &Session) -> Route {
    let mut host = false;
    let mut authenticated = false;
    let mut origin = false;
    let mut json = false;
    let mut length = None;
    let mut api = false;
    for header in request.headers.iter() {
        let Ok(value) = std::str::from_utf8(header.value) else {
            return Route::Denied;
        };
        match header.name.to_ascii_lowercase().as_str() {
            "host" if host || value != session.host => return Route::Denied,
            "host" => host = true,
            "origin" if origin || value != format!("http://{}", session.host) => {
                return Route::Denied;
            }
            "origin" => origin = true,
            "x-spore" => api = value == "1",
            "transfer-encoding" => return Route::Denied,
            "content-type" if json || !value.eq_ignore_ascii_case("application/json") => {
                return Route::Denied;
            }
            "content-type" => json = true,
            "content-length" => {
                if length.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Route::Denied;
                }
                let Ok(n) = value.parse::<usize>() else {
                    return Route::Denied;
                };
                length = Some(n);
            }
            "sec-fetch-site" if !matches!(value, "none" | "same-origin") => return Route::Denied,
            "cookie" => authenticated = value.split(';').any(|c| c.trim() == session.cookie),
            _ => {}
        }
    }
    if !host {
        return Route::Denied;
    }
    match (request.method, request.path, length.unwrap_or(0)) {
        (Some("GET"), Some("/"), 0) => Route::Page,
        (Some("GET"), Some("/style.css"), 0) => Route::Style,
        (Some("GET"), Some("/spore.svg" | "/spore-mark.svg"), 0) => {
            Route::Logo(include_str!("../assets/logo/spore-mark.svg"))
        }
        (Some("GET"), Some("/spore-wordmark.svg"), 0) => {
            Route::Logo(include_str!("../assets/logo/spore-wordmark.svg"))
        }
        (Some("GET"), Some("/spore-logo.svg"), 0) => {
            Route::Logo(include_str!("../assets/logo/spore-logo.svg"))
        }
        (Some("GET"), Some("/spore-reversed.svg"), 0) => {
            Route::Logo(include_str!("../assets/logo/spore-reversed.svg"))
        }
        (Some("GET"), Some("/app.js"), 0) => Route::Script(include_str!("app.js")),
        (Some("GET"), Some("/chat.js"), 0) => Route::Script(include_str!("chat.js")),
        (Some("GET"), Some("/folders.js"), 0) => Route::Script(include_str!("folders.js")),
        (Some("GET"), Some("/preferences.js"), 0) => Route::Script(include_str!("preferences.js")),
        (Some("GET"), Some("/api/events"), 0) if authenticated => Route::Events,
        (Some("GET"), Some("/api/state"), 0) if authenticated && api => Route::State,
        (Some("GET"), Some(path), 0) if authenticated && api && path.starts_with("/api/chats/") => {
            Route::Chats(path[11..].to_owned())
        }
        (
            Some("POST"),
            Some(
                path @ ("/api/run" | "/api/control" | "/api/search" | "/api/folders"
                | "/api/models" | "/api/models/test"),
            ),
            n @ 1..=65536,
        ) if authenticated && api && origin && json => Route::Submit(
            n,
            match path {
                "/api/run" => "run",
                "/api/folders" => "folders",
                "/api/models" => "models",
                "/api/models/test" => "model_test",
                "/api/search" => "search",
                _ => "control",
            },
        ),
        _ => Route::Denied,
    }
}

async fn read_route(socket: &mut TcpStream, session: &Session) -> io::Result<Route> {
    let mut buf = [0; 8192];
    let mut used = 0;
    while used < buf.len() {
        let n = socket.read(&mut buf[used..]).await?;
        if n == 0 {
            break;
        }
        used += n;
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut req = httparse::Request::new(&mut headers);
        match req.parse(&buf[..used]) {
            Ok(httparse::Status::Complete(start)) => {
                let target = route(&req, session);
                let Route::Submit(length, control) = target else {
                    return Ok(target);
                };
                if used - start > length {
                    return Ok(Route::Denied);
                }
                let mut body = vec![0; length];
                body[..used - start].copy_from_slice(&buf[start..used]);
                socket.read_exact(&mut body[used - start..]).await?;
                return Ok(match control {
                    "run" => Route::Run(body),
                    "folders" => Route::Folders(body),
                    "models" => Route::Models(body),
                    "model_test" => Route::ModelTest(body),
                    "search" => Route::Search(body),
                    _ => Route::Control(body),
                });
            }
            Ok(httparse::Status::Partial) => continue,
            Err(_) => break,
        }
    }
    Ok(Route::Denied)
}

pub async fn handle(mut socket: TcpStream, session: &Session) -> io::Result<()> {
    let target = timeout(LIMIT, read_route(&mut socket, session)).await??;
    let mut cookie = String::new();
    let state;
    let (status, mime, body) = match target {
        Route::Page => {
            cookie = format!(
                "Set-Cookie: {}; Path=/api; HttpOnly; SameSite=Strict\r\n",
                session.cookie
            );
            ("200 OK", "text/html", include_str!("index.html"))
        }
        Route::Style => ("200 OK", "text/css", include_str!("style.css")),
        Route::Logo(svg) => ("200 OK", "image/svg+xml", svg),
        Route::Script(script) => ("200 OK", "text/javascript", script),
        Route::Events => return stream(socket, session).await,
        Route::Chats(id) => {
            state = session.chats(&id).to_string();
            ("200 OK", "application/json", state.as_str())
        }
        Route::Folders(body) => {
            // 挂载盘可能较慢，目录 I/O 不占用工作台事件循环或会话锁。
            let db = session.bench.lock().unwrap().data_dir();
            let listing = tokio::task::spawn_blocking(move || {
                let db = db.ok_or("本机资料库未打开")?;
                let query = serde_json::from_slice(&body).map_err(|_| "目录请求无效")?;
                super::folders::list(query, &db)
            })
            .await
            .map_err(io::Error::other)?;
            match listing {
                Ok(page) => {
                    state = serde_json::to_string(&page)?;
                    ("200 OK", "application/json", state.as_str())
                }
                Err(message) => ("400 Bad Request", "text/plain", message),
            }
        }
        Route::Models(body) => match serde_json::from_slice::<super::profile::ModelQuery>(&body) {
            Ok(q) if !session.current_ticket(&q.ticket) => (
                "409 Conflict",
                "text/plain",
                "设置已更新，请重新打开模型配置",
            ),
            Ok(q) => match super::profile::list_models(q).await {
                Ok(ids) => {
                    state = serde_json::to_string(&ids)?;
                    ("200 OK", "application/json", state.as_str())
                }
                Err(message) => ("400 Bad Request", "text/plain", message),
            },
            Err(_) => ("400 Bad Request", "text/plain", "请检查模型地址和密钥字段"),
        },
        Route::ModelTest(body) => match serde_json::from_slice(&body) {
            Ok(test) => match session.test_model(test).await {
                Ok(()) => ("200 OK", "text/plain", "测试成功"),
                Err(message) => ("409 Conflict", "text/plain", message),
            },
            Err(_) => ("400 Bad Request", "text/plain", "请选择要测试的模型"),
        },
        Route::Search(body) => {
            #[derive(serde::Deserialize)]
            struct Search {
                query: String,
                scope: String,
            }
            match serde_json::from_slice::<Search>(&body) {
                Ok(q) => {
                    state = session.search(&q.query, &q.scope).to_string();
                    ("200 OK", "application/json", state.as_str())
                }
                Err(_) => ("400 Bad Request", "text/plain", "搜索条件无效"),
            }
        }
        Route::Control(body) => match serde_json::from_slice(&body) {
            Ok(input) => match session.control(input) {
                Ok(()) => ("200 OK", "text/plain", "操作已接受"),
                Err(message) => ("409 Conflict", "text/plain", message),
            },
            Err(_) => ("400 Bad Request", "text/plain", "请检查操作字段"),
        },
        Route::State => {
            let memory = tokio::task::spawn_blocking(metrics::sample)
                .await
                .unwrap_or_default();
            let mut snapshot = session.state();
            snapshot["memory"] = memory;
            state = snapshot.to_string();
            ("200 OK", "application/json", state.as_str())
        }
        Route::Run(body) => match serde_json::from_slice(&body) {
            Ok(input) => match session.start(input) {
                Ok(id) => {
                    state = id;
                    ("202 Accepted", "text/plain", state.as_str())
                }
                Err(message) => ("409 Conflict", "text/plain", message),
            },
            Err(_) => ("400 Bad Request", "text/plain", "请检查任务字段"),
        },
        Route::Denied | Route::Submit(..) => ("403 Forbidden", "text/plain", "拒绝访问"),
    };
    let header = format!(
        "HTTP/1.1 {status}\r\n{COMMON}{cookie}Content-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    timeout(LIMIT, socket.write_all(header.as_bytes())).await??;
    timeout(LIMIT, socket.write_all(body.as_bytes())).await?
}

async fn stream(mut socket: TcpStream, session: &Session) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 200 OK\r\n{COMMON}Content-Type: text/event-stream\r\n\r\nretry: 1500\n\n"
    );
    timeout(LIMIT, socket.write_all(header.as_bytes())).await??;
    let mut rx = session.replay.subscribe();
    session.first_view.notify_one();
    let mut sent = 0;
    loop {
        // 只复制有界的共享引用，不在等待浏览器时占用快照锁。
        let (frames, finished) = {
            let replay = rx.borrow_and_update();
            let skip = replay.frames.len().saturating_sub(replay.sequence - sent);
            sent = replay.sequence;
            (
                replay.frames.iter().skip(skip).cloned().collect::<Vec<_>>(),
                replay.finished,
            )
        };
        for frame in frames {
            timeout(LIMIT, socket.write_all(frame.as_bytes())).await??;
        }
        if finished || rx.changed().await.is_err() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    async fn get(session: &Session, request: &str) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let server = listener.accept().await.unwrap().0;
        let mut response = String::new();
        let (result, _) = tokio::join!(handle(server, session), async {
            client.write_all(request.as_bytes()).await.unwrap();
            client.read_to_string(&mut response).await.unwrap();
        });
        result.unwrap();
        response
    }

    #[tokio::test]
    async fn brand_assets_are_embedded_svg_files() {
        let s = Session::new("127.0.0.1:7878".into());
        for (path, svg) in [
            (
                "/spore-mark.svg",
                include_str!("../assets/logo/spore-mark.svg"),
            ),
            (
                "/spore-wordmark.svg",
                include_str!("../assets/logo/spore-wordmark.svg"),
            ),
            (
                "/spore-logo.svg",
                include_str!("../assets/logo/spore-logo.svg"),
            ),
            (
                "/spore-reversed.svg",
                include_str!("../assets/logo/spore-reversed.svg"),
            ),
        ] {
            let response = get(
                &s,
                &format!("GET {path} HTTP/1.1\r\nHost: {}\r\n\r\n", s.host),
            )
            .await;
            let (headers, body) = response.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 200"), "{path}");
            assert!(headers.contains("Content-Type: image/svg+xml"));
            assert_eq!(body, svg);
        }
    }

    #[tokio::test]
    async fn rejects_other_hosts_origins_and_missing_sessions() {
        let s = Session::new("127.0.0.1:7878".into());
        let page = get(&s, &format!("GET / HTTP/1.1\r\nHost: {}\r\n\r\n", s.host)).await;
        assert!(page.starts_with("HTTP/1.1 200"));
        assert!(page.contains("HttpOnly; SameSite=Strict"));
        for (path, headers) in [
            ("GET /", "Host: unknown"),
            ("POST /", "Host: 127.0.0.1:7878"),
            ("GET /api/events", "Host: 127.0.0.1:7878"),
            ("GET /api/events", "Host: 127.0.0.1:7878\r\nCookie: invalid"),
            ("GET /", "Host: 127.0.0.1:7878\r\nOrigin: null"),
            (
                "GET /",
                "Host: 127.0.0.1:7878\r\nSec-Fetch-Site: cross-site",
            ),
        ] {
            let request = format!("{path} HTTP/1.1\r\n{headers}\r\n\r\n");
            assert!(get(&s, &request).await.starts_with("HTTP/1.1 403"));
        }
    }

    #[tokio::test]
    async fn reconnect_replays_the_same_finished_session() {
        let s = Session::new("127.0.0.1:7878".into());
        s.replay.send_modify(|r| {
            r.sequence = 1;
            r.frames.push_back("id: 1\ndata: {}\n\n".into());
            r.finished = true;
        });
        let req = format!(
            "GET /api/events HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\n\r\n",
            s.host, s.cookie
        );
        let first = get(&s, &req).await;
        assert!(first.contains("text/event-stream"));
        assert!(first.ends_with("id: 1\ndata: {}\n\n"));
        assert_eq!(first, get(&s, &req).await);
    }

    #[tokio::test]
    async fn list_models_is_explicit_same_origin_and_only_returns_ids() {
        let s = Session::new("127.0.0.1:7878".into());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let request = |ticket: serde_json::Value| {
            let data = serde_json::json!({"ticket":ticket,"api_key":"test-only-token","endpoint":format!("http://{}/api/v1/responses",listener.local_addr().unwrap())}).to_string();
            format!(
                "POST /api/models HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nX-Spore: 1\r\nOrigin: http://{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
                s.host,
                s.cookie,
                s.host,
                data.len()
            )
        };
        let before = s.state();
        let valid = request(before["ticket"].clone());
        assert!(
            get(&s, &valid.replace("Origin:", "Other:"))
                .await
                .starts_with("HTTP/1.1 403")
        );
        assert!(
            get(&s, &request("stale".into()))
                .await
                .starts_with("HTTP/1.1 409")
        );
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len() < 4096 {
                request.push(socket.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /api/v1/models HTTP/1.1"));
            assert!(
                request
                    .to_lowercase()
                    .contains("authorization: bearer test-only-token")
            );
            let body = r#"{"data":[{"id":"chat-b","extra":"private"},{"id":"chat-a"},{"id":"chat-b"},{"id":"test-only-token"}]}"#;
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        };
        let (response, _) = timeout(LIMIT, async { tokio::join!(get(&s, &valid), server) })
            .await
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 200"));
        assert_eq!(
            response.split_once("\r\n\r\n").unwrap().1,
            r#"["chat-a","chat-b"]"#
        );
        assert_eq!(s.state(), before);
    }

    #[tokio::test]
    async fn model_test_is_one_shot_and_never_opens_a_chat() {
        use serde_json::{Value, json};
        use tokio::io::{AsyncBufReadExt, BufReader};

        let s = Session::new("127.0.0.1:7878".into());
        let dir = tempfile::tempdir().unwrap();
        s.bench
            .lock()
            .unwrap()
            .restore(
                crate::store::Store::open(&dir.path().join("db")).unwrap(),
                &[],
            )
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!(
            "http://{}/v1/chat/completions",
            listener.local_addr().unwrap()
        );
        s.control(
            serde_json::from_value(
                json!({"action":"manage", "ticket":s.state()["ticket"],"change":{
                    "kind":"save_model", "preferred":true, "api_key":"fixture-only", "model":{
                        "id":0,"name":"test","provider":"local","model":"test","endpoint":endpoint,
                        "enabled":true,"calls":8,"output":8192
                    }
                }}),
            )
            .unwrap(),
        )
        .unwrap();
        let before = s.chats("");
        let request = |input: Value| {
            format!(
                "POST /api/models/test HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nX-Spore: 1\r\nOrigin: http://{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{input}",
                s.host,
                s.cookie,
                s.host,
                input.to_string().len()
            )
        };
        let chat_ticket = s.state()["ticket"].clone();
        let ticket = s.state()["test_ticket"].clone();
        for invalid in [
            json!({"ticket":ticket,"profile":0}),
            json!({"ticket":ticket,"profile":1,"goal":"不能提供提示词"}),
        ] {
            assert!(get(&s, &request(invalid)).await.starts_with("HTTP/1.1 400"));
        }
        for status in [200, 401] {
            let req = request(json!({"ticket":s.state()["test_ticket"],"profile":1}));
            assert!(
                get(&s, &req.replace("Origin:", "Other:"))
                    .await
                    .starts_with("HTTP/1.1 403")
            );
            let server = async {
                let mut reader = BufReader::new(listener.accept().await.unwrap().0);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
                }
                let headers = headers.to_ascii_lowercase();
                assert!(headers.starts_with("post /v1/chat/completions "));
                assert!(headers.contains("authorization: bearer fixture-only"));
                let len = headers
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut bytes = vec![0; len];
                reader.read_exact(&mut bytes).await.unwrap();
                let data: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(
                    data["messages"],
                    json!([{"role":"user","content":"请仅回复 OK"}])
                );
                assert_eq!(data["max_tokens"], 512);
                assert!(data.get("tools").is_none() && !data.to_string().contains("fixture-only"));
                let body = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"不应回显"}}]});
                let reply = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.to_string().len()
                );
                reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
            };
            let (reply, ()) = timeout(LIMIT, async { tokio::join!(get(&s, &req), server) })
                .await
                .unwrap();
            assert_eq!(reply.starts_with("HTTP/1.1 200"), status == 200);
            assert!(!reply.contains("不应回显") && !reply.contains("fixture-only"));
            assert!(get(&s, &req).await.starts_with("HTTP/1.1 409"));
            assert_eq!(s.state()["ticket"], chat_ticket);
            assert!(s.state()["run"].is_null());
            assert_eq!(s.state()["models"][0]["output"], 8192);
            assert_eq!(s.chats(""), before);
        }
    }

    #[tokio::test]
    async fn folder_browsing_requires_same_origin_and_never_grants_access() {
        use serde_json::{Value, json};
        use std::fs;

        let tmp = tempfile::Builder::new().prefix("spore").tempdir().unwrap();
        let db = tmp.path().join("private-store");
        let sub = tmp.path().join("项目 甲");
        fs::create_dir_all(sub.join("下一层")).unwrap();
        fs::create_dir(tmp.path().join(".hidden")).unwrap();
        fs::write(tmp.path().join("不列出.txt"), "不读取").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sub, tmp.path().join("link")).unwrap();
        let s = Session::new("127.0.0.1:7878".into());
        s.bench
            .lock()
            .unwrap()
            .restore(crate::store::Store::open(&db).unwrap(), &[])
            .unwrap();
        let before = s.state();
        let request = |data: Value| {
            format!(
                "POST /api/folders HTTP/1.1\r\nHost: {}\r\nCookie: {}\r\nX-Spore: 1\r\nOrigin: http://{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
                s.host,
                s.cookie,
                s.host,
                data.to_string().len()
            )
        };
        let valid = request(json!({"path":tmp.path()}));
        for invalid in [
            valid.replace("Origin:", "Other:"),
            valid.replace("Cookie:", "Other:"),
            valid.replace("X-Spore: 1", "X-Spore: 0"),
            valid.replace("Origin: http://", "Origin: https://"),
            valid.replace("application/json", "text/plain"),
            valid.replace("POST /api/folders", "GET /api/folders"),
        ] {
            assert!(get(&s, &invalid).await.starts_with("HTTP/1.1 403"));
        }
        let page = get(&s, &valid).await;
        let (headers, body) = page.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.contains("Cache-Control: no-store"));
        let data: Value = serde_json::from_str(body).unwrap();
        assert_eq!(data["folders"], json!(["项目 甲"]));
        assert_eq!(data["selectable"], false); // 不能把包含资料库的父目录授权出去
        let page = get(&s, &request(json!({"path":sub}))).await;
        let data: Value = serde_json::from_str(page.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(data["folders"], json!(["下一层"]));
        assert_eq!(data["selectable"], true);
        for path in [
            db,
            tmp.path().join(".hidden"),
            tmp.path().join("link"),
            sub.join(".."),
            tmp.path().join("不列出.txt"),
            "/".into(),
            "/etc".into(),
            "relative".into(),
        ] {
            let response = get(&s, &request(json!({"path":path}))).await;
            assert!(response.starts_with("HTTP/1.1 400"));
            assert!(!response.contains("不读取"));
        }
        assert_eq!(s.state(), before);
    }

    #[tokio::test]
    async fn only_same_origin_confirmed_json_starts_once() {
        let s = Session::new("127.0.0.1:7878".into());
        let auth = format!("Host: {}\r\nCookie: {}\r\nX-Spore: 1", s.host, s.cookie);
        let get_state = format!("GET /api/state HTTP/1.1\r\n{auth}\r\n\r\n");
        let initial = get(&s, &get_state).await;
        assert!(initial.contains("\"run\":null") && initial.contains("\"rss\":"));
        let input = serde_json::json!({"ticket":s.state()["ticket"],"profile":0,"goal":"16 + 7","confirmed":true,"files":false});
        let request = format!(
            "POST /api/run HTTP/1.1\r\n{auth}\r\nOrigin: http://{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{input}",
            s.host,
            input.to_string().len()
        );
        for invalid in [
            request.replace("Origin:", "Other:"),
            request.replace("X-Spore: 1", "X-Spore: 0"),
            request.replace("Cookie:", "Other:"),
            request.replace("application/json", "text/plain"),
            request.replace("Content-Length:", "Content-Length: 1\r\nContent-Length:"),
            request.replace("Origin: http://", "Origin: https://"),
        ] {
            assert!(get(&s, &invalid).await.starts_with("HTTP/1.1 403"));
        }
        assert!(s.state()["run"].is_null());
        assert!(get(&s, &request).await.starts_with("HTTP/1.1 202"));
        assert!(get(&s, &request).await.starts_with("HTTP/1.1 409"));
        assert!(!get(&s, &get_state).await.contains("16 + 7"));
    }
}
