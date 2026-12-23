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
    Script,
    ChatScript,
    Preferences,
    Events,
    State,
    Chats(String),
    Submit(usize, &'static str),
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
        (Some("GET"), Some("/app.js"), 0) => Route::Script,
        (Some("GET"), Some("/chat.js"), 0) => Route::ChatScript,
        (Some("GET"), Some("/preferences.js"), 0) => Route::Preferences,
        (Some("GET"), Some("/api/events"), 0) if authenticated => Route::Events,
        (Some("GET"), Some("/api/state"), 0) if authenticated && api => Route::State,
        (Some("GET"), Some(path), 0) if authenticated && api && path.starts_with("/api/chats/") => {
            Route::Chats(path[11..].to_owned())
        }
        (
            Some("POST"),
            Some(path @ ("/api/run" | "/api/control" | "/api/search")),
            n @ 1..=65536,
        ) if authenticated && api && origin && json => Route::Submit(
            n,
            match path {
                "/api/run" => "run",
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
        Route::Script => ("200 OK", "text/javascript", include_str!("app.js")),
        Route::ChatScript => ("200 OK", "text/javascript", include_str!("chat.js")),
        Route::Preferences => ("200 OK", "text/javascript", include_str!("preferences.js")),
        Route::Events => return stream(socket, session).await,
        Route::Chats(id) => {
            state = session.chats(&id).to_string();
            ("200 OK", "application/json", state.as_str())
        }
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
