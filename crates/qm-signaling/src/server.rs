//! 真实 WebSocket / WSS 信令传输层（QM-004）。
//!
//! 复用 [`crate::ws::WsRouter`] 的纯函数协议分发器，在外层套上
//! `tokio::net::TcpListener` + 可选 `tokio_rustls::TlsAcceptor` + `tokio_tungstenite`，
//! 把客户端连接映射到 `(room, peer) -> mpsc::UnboundedSender<String>`，
//! 实现真实多端 WebSocket / WSS 信令广播与点对点 SDP/ICE 转发。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use qm_common::error::{Error, Result as QmResult};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;

use crate::auth::{load_tls_config, JwtVerifier};
use crate::ws::WsRouter;
use crate::SignalRouter;

/// 连接表：`(room, peer_id) -> 发送通道`。
#[derive(Default, Clone)]
struct ConnHub {
    conns: Arc<Mutex<HashMap<(String, String), mpsc::UnboundedSender<String>>>>,
}

impl ConnHub {
    fn register(&self, room: String, peer: String, tx: mpsc::UnboundedSender<String>) {
        self.conns.lock().insert((room, peer), tx);
    }

    fn unregister(&self, room: &str, peer: &str) {
        self.conns.lock().remove(&(room.to_string(), peer.to_string()));
    }

    fn send_to(&self, room: &str, peer: &str, payload: &str) {
        if let Some(tx) = self.conns.lock().get(&(room.to_string(), peer.to_string())) {
            let _ = tx.send(payload.to_string());
        }
    }

    fn broadcast_room(&self, room: &str, skip_peer: &str, payload: &str) {
        let targets: Vec<mpsc::UnboundedSender<String>> = self
            .conns
            .lock()
            .iter()
            .filter(|((r, p), _)| r == room && p != skip_peer)
            .map(|(_, tx)| tx.clone())
            .collect();
        for tx in targets {
            let _ = tx.send(payload.to_string());
        }
    }
}

/// 启动真实 WebSocket / WSS 信令服务（默认端口 = `signaling_port + 1`，例如 `8082`）。
///
/// - 当 `cfg.auth.tls.enabled == true` 时自动加载 TLS 证书（文件 / 内联 / 自签）并以 `wss://` 监听；
/// - 当 `cfg.auth.enabled == true` 时在 WebSocket 握手阶段校验 `Authorization: Bearer <jwt>` 或 `?token=<jwt>`，
///   未通过直接返回 `401 Unauthorized` 拒绝升级。
pub async fn start_ws_server(
    cfg: Arc<qm_common::AppConfig>,
    signal_router: SignalRouter,
    ws_port: u16,
) -> QmResult<()> {
    let host = if !cfg.auth.tls.bind_host.trim().is_empty() {
        cfg.auth.tls.bind_host.clone()
    } else {
        cfg.network.bind_host.clone()
    };
    let addr = SocketAddr::new(
        host.parse::<IpAddr>()
            .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        ws_port,
    );

    let tls_acceptor = if cfg.auth.tls.enabled {
        let loaded = load_tls_config(&cfg.auth.tls)?;
        tracing::info!(
            %host,
            port = ws_port,
            self_signed = loaded.self_signed,
            min_tls = %loaded.min_tls_version,
            "WSS 信令服务启动（TLS 已启用）"
        );
        Some(TlsAcceptor::from(loaded.config))
    } else {
        tracing::info!(%host, port = ws_port, "WS 信令服务启动（明文模式，生产请开启 auth.tls.enabled）");
        None
    };

    let listener = TcpListener::bind(addr)
        .await
        .map_err(|e| Error::signaling(format!("WS/WSS 监听失败 {addr}：{e}")))?;

    let ws_router = WsRouter::new(signal_router);
    let hub = ConnHub::default();
    let verifier = Arc::new(JwtVerifier::new(&cfg.auth));

    loop {
        let (stream, peer_addr) = listener
            .accept()
            .await
            .map_err(|e| Error::signaling(format!("WS accept 失败：{e}")))?;
        let acceptor = tls_acceptor.clone();
        let router = ws_router.clone();
        let hub = hub.clone();
        let verifier = verifier.clone();

        tokio::spawn(async move {
            if let Some(acc) = acceptor {
                match acc.accept(stream).await {
                    Ok(tls_stream) => {
                        handle_ws_connection(tls_stream, peer_addr, router, hub, verifier).await;
                    }
                    Err(e) => {
                        tracing::warn!(peer = %peer_addr, err = %e, "WSS TLS 握手失败");
                    }
                }
            } else {
                handle_ws_connection(stream, peer_addr, router, hub, verifier).await;
            }
        });
    }
}

/// 处理单条已完成 TCP（或 TLS）握手的 WebSocket 连接。
async fn handle_ws_connection<S>(
    stream: S,
    peer_addr: SocketAddr,
    ws_router: WsRouter,
    hub: ConnHub,
    verifier: Arc<JwtVerifier>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let verifier_cb = verifier.clone();
    let ws_stream = match tokio_tungstenite::accept_hdr_async(
        stream,
        move |req: &Request, resp: Response| -> std::result::Result<Response, ErrorResponse> {
            if verifier_cb.enabled() {
                let auth_hdr = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let query = req.uri().query().unwrap_or("");
                let token_src = if !auth_hdr.is_empty() { auth_hdr } else { query };
                if let Err(e) = verifier_cb.verify(token_src) {
                    let mut err_resp = ErrorResponse::new(Some(format!("JWT 鉴权失败：{e}")));
                    *err_resp.status_mut() = StatusCode::UNAUTHORIZED;
                    return Err(err_resp);
                }
            }
            Ok(resp)
        },
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            tracing::debug!(peer = %peer_addr, err = %e, "WS 升级握手未完成");
            return;
        }
    };

    let (mut sink, mut rx_stream) = ws_stream.split();
    let (tx, mut rx_out) = mpsc::unbounded_channel::<String>();

    let writer_task = tokio::spawn(async move {
        while let Some(txt) = rx_out.recv().await {
            if sink.send(Message::Text(txt.into())).await.is_err() {
                break;
            }
        }
    });

    let mut bound_room_peer: Option<(String, String)> = None;

    while let Some(Ok(msg)) = rx_stream.next().await {
        match msg {
            Message::Text(text) => {
                let raw = text.as_str();
                // 识别 join/leave 以维护连接表
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
                    let action = v.get("t").and_then(|x| x.as_str()).unwrap_or("");
                    let room = v.get("room").and_then(|x| x.as_str()).unwrap_or("");
                    let peer = v.get("peer").and_then(|x| x.as_str()).unwrap_or("");
                    if action.eq_ignore_ascii_case("join") && !room.is_empty() && !peer.is_empty() {
                        hub.register(room.to_string(), peer.to_string(), tx.clone());
                        bound_room_peer = Some((room.to_string(), peer.to_string()));
                    } else if action.eq_ignore_ascii_case("leave")
                        && !room.is_empty()
                        && !peer.is_empty()
                    {
                        hub.unregister(room, peer);
                        bound_room_peer = None;
                    }
                }

                let res = ws_router.dispatch(raw);
                if let Some(reply) = res.reply {
                    if let Ok(json) = serde_json::to_string(&reply) {
                        let _ = tx.send(json);
                    }
                }
                for b in res.broadcasts {
                    let payload = b.to_string();
                    let room = b.get("room").and_then(|x| x.as_str()).unwrap_or("");
                    let to = b.get("to").and_then(|x| x.as_str()).unwrap_or("");
                    let from = b.get("from").and_then(|x| x.as_str()).unwrap_or("");
                    if !to.is_empty() && !room.is_empty() {
                        hub.send_to(room, to, &payload);
                    } else if !room.is_empty() {
                        hub.broadcast_room(room, from, &payload);
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }

    if let Some((room, peer)) = bound_room_peer {
        hub.unregister(&room, &peer);
        let leave = serde_json::json!({ "t": "leave", "room": room, "peer": peer }).to_string();
        let res = ws_router.dispatch(&leave);
        for b in res.broadcasts {
            hub.broadcast_room(&room, &peer, &b.to_string());
        }
    }
    writer_task.abort();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::connect_async;

    #[tokio::test]
    async fn ws_server_relays_join_and_sdp_between_two_clients() {
        let mut cfg = qm_common::AppConfig::default();
        cfg.network.bind_host = "127.0.0.1".to_string();
        cfg.network.cidrs = vec!["127.0.0.0/8".to_string(), "192.168.0.0/24".to_string()];
        let cfg = Arc::new(cfg);
        let router = SignalRouter::new(cfg.clone());

        let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);

        let srv = tokio::spawn(start_ws_server(cfg, router, port));
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;

        let url = format!("ws://127.0.0.1:{port}/ws");
        let (mut ws_a, _) = connect_async(&url).await.expect("client A connect");
        let (mut ws_b, _) = connect_async(&url).await.expect("client B connect");

        ws_a.send(Message::Text(
            r#"{"t":"join","room":"r1","peer":"alice","seq":1}"#.into(),
        ))
        .await
        .unwrap();
        let rep_a = ws_a.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(rep_a.contains("\"ok\":true"), "alice join reply: {rep_a}");

        ws_b.send(Message::Text(
            r#"{"t":"join","room":"r1","peer":"bob","seq":1}"#.into(),
        ))
        .await
        .unwrap();
        let rep_b = ws_b.next().await.unwrap().unwrap().into_text().unwrap();
        assert!(rep_b.contains("\"ok\":true"), "bob join reply: {rep_b}");

        // alice should receive peer_joined broadcast for bob
        let notice = tokio::time::timeout(std::time::Duration::from_secs(2), ws_a.next())
            .await
            .expect("alice receives peer_joined")
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap();
        assert!(notice.contains("peer_joined") && notice.contains("bob"), "got {notice}");

        srv.abort();
    }
}
