//! ICE 网关：浏览器 ↔ QM-SFU 的 SDP/ICE 互换端点。
//!
//! 角色：信令只做「谁把 SDP 交给谁」，媒体仍走 ICE 直连。一次互通会话里正好两方
//! （一个浏览器 tab + 一个 SFU 节点），网关按房间把它们配对，互为对端：
//! ```text
//!   POST /session/register               → { sid, peers: [...] }
//!   POST /session/{sid}/sdp   (提交)      → { sdp: <对端 SDP 或 null> }
//!   GET  /session/{sid}/sdp   (拉取)      → { sdp, kind }        ← 轮询用
//!   POST /session/{sid}/ice   (提交)      → { candidates: [对端] }
//!   GET  /session/{sid}/ice   (自查)      → { candidates: [自己] }
//!   GET  /session/{sid}/peer-ice          → { candidates: [对端] }  ← offerer 轮询用
//!   GET  /session/{sid}/summary           → { session, peer }
//!   GET  /sessions                          → 全部会话（按房间）
//!   GET  / /interop/index.html             → 本地验证页
//!   GET  /healthz                           → 存活
//!   *   /room/*                            → 转发给 SignalRouter（同一套准入）
//! ```
//
//! 私有化约束（Epic 全局约束 3/5）：
//! * 只监听配置的 `network.bind_host`（内网 IPv4），端口 = 信令端口 + 2；
//! * `iceServers` 恒为空 —— 内网 host candidate 直连，不接触公网 STUN/TURN；
//! * 只存 SDP 文本与 candidate 字符串，不落地任何媒体字节，会话在进程内存里
//!   按 [`SESSION_TTL`] 回收。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use http::{Method, Request, Response, StatusCode};
use parking_lot::Mutex;
use qm_common::error::{Error, Result as QmResult};
use serde::{Deserialize, Serialize};
use tracing::debug;

use crate::SignalRouter;

/// 网关路径前缀（与信令的 `/room` 隔离，避免路由冲突）。
pub const SESSION_PREFIX: &str = "/session";
/// 会话空闲超时（无请求即回收，防止长跑内存累积）。
pub const SESSION_TTL: Duration = Duration::from_secs(300);
/// 单次 HTTP body 最大字节数（防止 OOM 与慢连接）。
/// SDP 典型 < 10KB，candidate 数组典型 < 50KB；留 256KB 余量足够。
pub const MAX_HTTP_BODY_BYTES: usize = 256 * 1024;
/// SDP 文本最大长度（字节）。RTP payload 7bit m-line 上限约 10KB。
pub const MAX_SDP_BYTES: usize = 64 * 1024;
/// 单个会话最多存储的 ICE candidate 数。防止内存被无限 candidate 列表耗尽。
/// ICE 候选总数极少超过 50，留 128 足够。
pub const MAX_ICE_CANDIDATES_PER_SESSION: usize = 256;
/// 单个 session/room 名称最大长度（防止极长字符串撑爆 HashMap）。
pub const MAX_IDENT_LEN: usize = 128;
/// 本地静态页根目录（相对 workspace 根）。
pub const PAGE_ROOT: &str = "web/interop/index.html";
/// 对标 Jitsi Meet 的完整 Web 视频会议室静态页。
pub const MEET_PAGE_ROOT: &str = "web/room/index.html";
/// Web SDK 静态目录。
pub const SDK_ROOT: &str = "web/sdk";

/// 一次互通会话的状态。
#[derive(Debug)]
struct Session {
    sid: String,
    role: String,
    room: String,
    /// 本方已提交的 SDP（`kind` 为 `offer` 或 `answer`）。
    ///
    /// 语义：**本会话自己提交给网关的 SDP**。浏览器 POST `/session/{sid}/sdp`
    /// 写进这里；SFU 侧按 browser sid 直接读（`get_sdp`），不再经 counterpart。
    local_sdp: Option<(String, String)>,
    /// 本方产生的 ICE candidate（完整 init 对象：`candidate` + `sdpMid` +
    /// `sdpMLineIndex`），待对端拉取或从 `POST /ice` 的返回值里收到。
    ///
    /// 必须是对象而不是裸字符串：`pc.addIceCandidate()` 规范要求同时给
    /// `sdpMid` 与 `sdpMLineIndex`，只带 `candidate` 文本会被浏览器拒绝。
    local_ice: Vec<serde_json::Value>,
    /// 对端发给本会话的 SDP（Hub 模式下 SFU 写给每个 browser 的 answer）。
    ///
    /// 这是「按 sid 直接寻址」的另一半：浏览器读 answer 走这个桶，SFU 写
    /// answer 也走这个桶，两者都不经 counterpart —— 否则 N:N 下 SFU 有多个
    /// browser，counterpart 只认第一个，永远配对不上。
    peer_sdp: Option<(String, String)>,
    /// 对端发给本会话的 ICE candidate（SFU 的 candidate 写给每个 browser）。
    peer_ice: Vec<serde_json::Value>,
    /// 本方发布的键值元数据（如 SFU 侧的媒体起始墙钟时间戳）。
    ///
    /// 网关只搬 JSON，不解析语义；对端通过 `GET /session/{sid}/summary` 的
    /// `meta` 字段读到，用于跨端对齐时间（端到端延迟测量的锚点）。
    meta: serde_json::Map<String, serde_json::Value>,
    /// 本方连接的 TCP 对端地址（网关从 HTTP LocalPeerAddr 记录）。
    ///
    /// 浏览器侧的 ICE candidate 地址被 mDNS 遮蔽成 <uuid>.local，SFU 无法
    /// 反查；这个字段让 SFU 拿到浏览器的真实字面 IP，从而把 .local 候选改写回
    /// 可直接使用的地址（见 demos/qm-demo/src/interop.rs）。
    remote_addr: Option<SocketAddr>,
    /// 最后一次活动（TTL 回收用）。
    last_active: Instant,
}

impl Session {
    /// 新建会话（`last_active` 取当前时刻；`Instant` 没有 `Default`）。
    fn new() -> Self {
        Self {
            sid: String::new(),
            role: String::new(),
            room: String::new(),
            local_sdp: None,
            local_ice: Vec::new(),
            peer_sdp: None,
            peer_ice: Vec::new(),
            meta: serde_json::Map::new(),
            remote_addr: None,
            last_active: Instant::now(),
        }
    }

    fn touch(&mut self) {
        self.last_active = Instant::now();
    }
}

/// 会话摘要（报告与断言用）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionSummary {
    pub sid: String,
    pub role: String,
    pub room: String,
    pub has_sdp: bool,
    pub sdp_kind: Option<String>,
    pub sdp_bytes: usize,
    pub ice_candidates: u32,
}

impl Session {
    fn summary(&self) -> SessionSummary {
        SessionSummary {
            sid: self.sid.clone(),
            role: self.role.clone(),
            room: self.room.clone(),
            has_sdp: self.local_sdp.is_some(),
            sdp_kind: self.local_sdp.as_ref().map(|(k, _)| k.clone()),
            sdp_bytes: self.local_sdp.as_ref().map(|(_, v)| v.len()).unwrap_or(0),
            ice_candidates: self.local_ice.len() as u32,
        }
    }
}

/// 网关内存状态（`Arc` 包裹以便在 hyper 的 handler 闭包里克隆）。
#[derive(Default)]
pub struct IceGatewayState {
    sessions: Mutex<HashMap<String, Session>>,
    /// sid -> 本方连接的 TCP 对端地址。
    ///
    /// remote_addr 是 TCP socket 层面的事实，不依赖信令消息：浏览器自己报的
    /// 地址被 mDNS 遮蔽时，这里仍能拿到它真实的字面 IP。
    remote_addrs: Mutex<HashMap<String, SocketAddr>>,
    /// 房间 → 会话（按登记顺序，用于确定对端）。
    rooms: Mutex<HashMap<String, Vec<String>>>,
    /// 只监听这个内网地址（Epic 约束 3）。
    bind_host: String,
    /// 监听端口（信令端口 + 2）。
    listen_port: u16,
    /// 最近一次 HTTP 请求头 `Host` 里携带的字面 IP（用于 `--bind 0.0.0.0` 或云服务器 1:1 EIP NAT 下自动把 SFU 的 `.local` / `0.0.0.0` 候选还原成浏览器可连通的目标 IP）。
    inferred_host_ip: Mutex<Option<IpAddr>>,
    /// 可选信令路由器：有则把 `/room/*` 转发给 [`SignalRouter`]（同一套准入校验），
    /// 没有则 `/room/*` 返回 502 —— 网关本身只负责 SDP 互换。
    router: Option<Arc<SignalRouter>>,
    /// 可选 JWT 校验器。`auth.enabled=false` 时为 `None`，全部会话路由直接放行。
    verifier: Option<Arc<crate::auth::JwtVerifier>>,
    /// ICE / STUN / TURN 服务器配置（对接 QuickRelay 等）。`None` 表示内网直连，
    /// 浏览器 `iceServers` 恒为空（Epic 约束 3：不接触公网 STUN/TURN）。
    ice: Option<qm_common::IceSettings>,
}

impl IceGatewayState {
    /// JWT 预校验入口。`verifier=None` 时直接放行。
    pub fn verify_auth(&self, auth_header: &str) -> QmResult<()> {
        if let Some(v) = &self.verifier {
            v.verify(auth_header).map(|_| ())
        } else {
            Ok(())
        }
    }

    /// 构造浏览器可用的 `iceServers` JSON 数组（来自 `config.ice`）。
    ///
    /// * 未配置（`ice=None` 或全空）→ `[]`（内网直连，Epic 约束 3）；
    /// * STUN URL → 无认证 server；
    /// * TURN URL → 优先签发临时凭证（`static_auth_secret` 已设），
    ///   否则回退到静态 `turn_username` / `turn_credential`；
    /// * `force_relay` → 提示浏览器 `iceTransportPolicy: "relay"`（通过 `relay` 标记）。
    ///
    /// `user` 是签发临时凭证时的客户端标识（用会话 sid 保证唯一）。
    pub fn build_ice_servers_json(&self, user: &str) -> serde_json::Value {
        let Some(ice) = &self.ice else {
            return serde_json::json!([]);
        };
        let mut servers: Vec<serde_json::Value> = Vec::new();
        for url in &ice.stun_urls {
            if url.trim().is_empty() {
                continue;
            }
            servers.push(serde_json::json!({ "urls": [url] }));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        for url in &ice.turn_urls {
            if url.trim().is_empty() {
                continue;
            }
            if ice.ephemeral_enabled() {
                let cred = crate::ice_dispatch::issue_ephemeral_turn_cred(
                    user,
                    ice.static_auth_secret.as_bytes(),
                    ice.ttl_secs(),
                    now,
                );
                servers.push(serde_json::json!({
                    "urls": [url],
                    "username": cred.username,
                    "credential": cred.credential,
                }));
            } else if !ice.turn_username.trim().is_empty() {
                servers.push(serde_json::json!({
                    "urls": [url],
                    "username": ice.turn_username,
                    "credential": ice.turn_credential,
                }));
            } else {
                // 无凭证的 TURN URL 浏览器会拒绝，仍原样下发以便前端诊断。
                servers.push(serde_json::json!({ "urls": [url] }));
            }
        }
        serde_json::Value::Array(servers)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct RegisterBody {
    room: String,
    #[serde(default = "default_role")]
    role: String,
}

fn default_role() -> String {
    "browser".to_string()
}

#[derive(Debug, Serialize, Deserialize)]
struct SdpBody {
    sdp: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct IceBody {
    /// 完整 init 对象（推荐，含 `sdpMid` / `sdpMLineIndex`），或兼容的裸
    /// `candidate` 字符串（旧客户端；会被包成 `{"candidate": ...}` 再存）。
    candidate: serde_json::Value,
}

/// 把 `POST /ice` 的 `candidate` 字段规整成完整 init 对象。
/// 把 candidate 归一成 JSON 对象（字符串形式会尽力解析，解析不了就包一层）。
/// WebSocket 信令（QM-004）复用同一份归一逻辑，保证两条信令通道语义一致。
pub fn normalize_candidate(v: &serde_json::Value) -> Result<serde_json::Value, String> {
    match v {
        serde_json::Value::Object(o) => Ok(serde_json::Value::Object(o.clone())),
        serde_json::Value::String(t) => {
            if t.trim().is_empty() {
                return Err("candidate 不能为空".to_string());
            }
            // 已经是完整 JSON 字符串也认（直接解析回对象）
            Ok(
                serde_json::from_str::<serde_json::Value>(t)
                    .map(|p| match p {
                        serde_json::Value::Object(o) => serde_json::Value::Object(o),
                        _ => serde_json::json!({ "candidate": t }),
                    })
                    .unwrap_or_else(|_| serde_json::json!({ "candidate": t })),
            )
        }
        _ => Err("candidate 必须是字符串或对象".to_string()),
    }
}

/// 网关里取出的 candidate 是否带 `sdpMid` / `sdpMLineIndex`（报告与断言用）。
pub fn candidate_is_complete(v: &serde_json::Value) -> bool {
    v.get("sdpMid").is_some() && v.get("sdpMLineIndex").is_some()
}

/// 把 ICE candidate 文本里的主机字段（第 4 个 token）替换成指定字面 IP。
pub fn replace_candidate_host(text: &str, ip: IpAddr) -> String {
    let toks: Vec<&str> = text.split_whitespace().collect();
    if toks.len() < 7 || !toks[0].starts_with("candidate:") {
        return text.to_string();
    }
    let host = toks[4];
    let mut rest = text;
    let mut offset = 0usize;
    loop {
        let Some(pos) = rest.find(host) else {
            return text.to_string();
        };
        let abs = offset + pos;
        let before = abs == 0 || text.as_bytes()[abs - 1].is_ascii_whitespace();
        let after = abs + host.len() >= text.len()
            || text.as_bytes()[abs + host.len()].is_ascii_whitespace();
        if before && after {
            let mut out = String::with_capacity(text.len() + 16);
            out.push_str(&text[..abs]);
            out.push_str(&ip.to_string());
            out.push_str(&text[abs + host.len()..]);
            return out;
        }
        offset = abs + 1;
        rest = &text[offset..];
    }
}

/// 把 ICE candidate 文本里的 mDNS 主机名（`<uuid>.local`）换成字面 IP。
///
/// `candidate:3228112346 1 udp 2113937151 <uuid>.local 59128 typ host ...`：
/// `split_whitespace` 后第 0 个是 `candidate:<foundation>`（注意 foundation 直接
/// 拼在冒号后面，不是空格分隔），第 4 个是主机名、第 5 个是端口。
/// 非 `.local` 候选原样返回 —— 只对 mDNS 遮蔽的地址做还原。
pub fn normalize_mdns_candidate(text: &str, ip: IpAddr) -> String {
    let toks: Vec<&str> = text.split_whitespace().collect();
    if toks.len() < 7 || !toks[0].starts_with("candidate:") {
        return text.to_string();
    }
    if !toks[4].ends_with(".local") {
        return text.to_string();
    }
    replace_candidate_host(text, ip)
}

impl IceGatewayState {
    pub fn new(router: Option<Arc<SignalRouter>>) -> Self {
        Self {
            bind_host: "127.0.0.1".to_string(),
            listen_port: crate::DEFAULT_SIGNALING_PORT + crate::ICE_GATEWAY_OFFSET,
            router,
            ..Default::default()
        }
    }

    /// 按配置构造：端口 = 信令端口 + 2，与信令 8081 / 媒体 8080 错开。
    /// 同时从 cfg.auth 初始化 JWT verifier（`auth.enabled=false` 时为 None）。
    pub fn from_config(
        cfg: &qm_common::AppConfig,
        router: Option<Arc<SignalRouter>>,
    ) -> Self {
        let verifier = crate::auth::JwtVerifier::new(&cfg.auth);
        let verifier = if verifier.enabled() {
            Some(Arc::new(verifier))
        } else {
            None
        };
        Self {
            bind_host: cfg.network.bind_host.clone(),
            listen_port: cfg.media.signaling_port.saturating_add(crate::ICE_GATEWAY_OFFSET),
            verifier,
            ice: Some(cfg.ice.clone()),
            ..Self::new(router)
        }
    }

    /// 监听端口。
    pub fn listen_port(&self) -> u16 {
        self.listen_port
    }

    /// 本机互通验证专用构造：只监听回环、端口显式指定、内网准入白名单齐全。
    pub fn for_local(bind_host: String, port: u16) -> Arc<Self> {
        let cfg = qm_common::AppConfig {
            network: qm_common::config::NetworkConfig {
                cidrs: vec![
                    "127.0.0.0/8".to_string(),
                    "192.168.0.0/24".to_string(),
                    "10.0.0.0/8".to_string(),
                    "172.16.0.0/12".to_string(),
                ],
                bind_host: bind_host.clone(),
            },
            ..Default::default()
        };
        let router = Arc::new(SignalRouter::new(Arc::new(cfg)));
        Arc::new(Self {
            bind_host,
            listen_port: port,
            router: Some(router),
            ..Default::default()
        })
    }

    /// 注入 STUN/TURN 配置（`config.ice`）到网关（链式）。
    ///
    /// 调用方通常这样用：`IceGatewayState::for_local(...).with_ice(ice)`。
    /// `ice=None` 时保持内网直连（`iceServers` 恒为空）。
    pub fn with_ice(self: Arc<Self>, ice: Option<qm_common::IceSettings>) -> Arc<Self> {
        let mut this = self;
        let s = Arc::get_mut(&mut this).expect("with_ice 需要在唯一持有前调用");
        s.ice = ice;
        this
    }

    /// 设置监听端口（默认 信令端口 + 2）。
    ///
    /// `&self`：`sessions` 是 `Mutex<HashMap>`，`lock()` 在 `&self` 上可用，
    /// 调用方拿到的是 `Arc<IceGatewayState>` 的共享引用。
    pub fn set_port(&mut self, port: u16) {
        self.listen_port = port;
    }

    /// 登记新会话，返回 sid（SFU 侧与浏览器侧各自登记一次）。
    pub fn register(&self, room: &str, role: &str) -> String {
        let sid = uuid::Uuid::new_v4().to_string();
        let mut s = Session::new();
        s.sid = sid.clone();
        s.room = room.to_string();
        s.role = role.to_string();
        self.sessions
            .lock()
            .insert(sid.clone(), s);
        self.rooms
            .lock()
            .entry(room.to_string())
            .or_default()
            .push(sid.clone());
        sid
    }

    /// 同房间里的对端（登记顺序上最近的一个非本人会话）。
    ///
    /// 锁顺序固定为 `rooms → sessions`（见 [`counterpart_by_room`]）；两个锁都在
    /// 同一函数内获取并释放，不会跨函数边界持锁。
    fn counterpart(&self, sid: &str) -> Option<String> {
        let room = {
            let sessions = self.sessions.lock();
            sessions.get(sid)?.room.clone()
        };
        self.counterpart_by_room(&room, sid)
    }

    /// 同房间里的对端（已知房间号；只拿一次锁，供已持 rooms 视图的调用方使用）。
    fn counterpart_by_room(&self, room: &str, sid: &str) -> Option<String> {
        let id = self.rooms.lock().get(room)?.iter().find(|s| s.as_str() != sid)?.clone();
        let sessions = self.sessions.lock();
        sessions.contains_key(&id).then_some(id)
    }

    /// 房间里的 SFU 会话 sid（Hub 模式：1 个 SFU + N 个浏览器）。
    ///
    /// 浏览器要拿「SFU 写给自己的 candidate」时，改写 mDNS/EIP 必须依据 **SFU
    /// 自己的地址**，不能依据浏览器的地址。用这个找 SFU sid。
    pub fn sfu_in_room(&self, room: &str) -> Option<String> {
        let sessions = self.sessions.lock();
        self.rooms
            .lock()
            .get(room)?
            .iter()
            .find(|s| sessions.get(*s).map(|x| x.role == "sfu").unwrap_or(false))
            .cloned()
    }

    /// 会话总数。
    pub fn live_sessions(&self) -> usize {
        self.sessions.lock().len()
    }

    /// 回收超过 [`SESSION_TTL`] 未活动的会话，返回回收数量。
    ///
    /// 同步清理三处内存：sessions（主体）、rooms（房间索引）、
    /// remote_addrs（TCP 对端地址）—— 任何一个漏清都会变成**永久泄漏**。
    pub fn reap_expired(&self) -> usize {
        let now = Instant::now();
        let stale: Vec<String> = {
            let sessions = self.sessions.lock();
            sessions
                .iter()
                // `sfu` 角色是网关侧的常驻实体（SFU 进程自己 register 的），
                // 不是会关闭的浏览器 tab：它等浏览器 offer 期间无任何写入，
                // 若按 TTL 回收，浏览器隔一会儿才连就发现 SFU 已不在房间。
                .filter(|(_, s)| s.role != "sfu")
                .filter(|(_, s)| now.duration_since(s.last_active) > SESSION_TTL)
                .map(|(sid, _)| sid.clone())
                .collect()
        };
        let mut removed = 0usize;
        if !stale.is_empty() {
            let mut sessions = self.sessions.lock();
            let mut rooms = self.rooms.lock();
            let mut addrs = self.remote_addrs.lock();
            for sid in &stale {
                if sessions.remove(sid).is_some() {
                    removed += 1;
                    addrs.remove(sid);
                    for list in rooms.values_mut() {
                        list.retain(|x| x.as_str() != sid);
                    }
                }
            }
            rooms.retain(|_, v| !v.is_empty());
        }
        if removed > 0 {
            debug!(removed, "已回收过期互通会话");
        }
        removed
    }

    /// 全部会话摘要（供 SFU 节点发现浏览器会话）。
    pub fn all_sessions(&self) -> Vec<SessionSummary> {
        self.sessions.lock().values().map(Session::summary).collect()
    }

    /// 写入「对端发给本会话」的 SDP（SFU 把 answer 写给 browser，浏览器经
    /// `GET /session/{sid}/sdp` 读到）。不走 counterpart —— N:N 下必须按 sid
    /// 直接寻址。
    pub fn set_peer_sdp(&self, sid: &str, kind: &str, sdp: String) -> bool {
        match self.sessions.lock().get_mut(sid) {
            Some(s) => {
                s.peer_sdp = Some((kind.to_string(), sdp));
                s.touch();
                true
            }
            None => false,
        }
    }

    /// 登记「对端发给本会话」的 ICE candidate（SFU 的 candidate 写给 browser，
    /// 浏览器经 `GET /session/{sid}/peer-ice` 读到）。
    pub fn add_peer_ice(&self, sid: &str, candidate: serde_json::Value) {
        if let Some(s) = self.sessions.lock().get_mut(sid) {
            s.peer_ice.push(candidate);
            s.touch();
        }
    }

    /// 从请求路径解析 sid 并登记本方 TCP 对端地址（只认 `/session/{sid}/...`）。
    ///
    /// 在每次请求进入路由前调用，`/session/register` 与后续消息都会被记录。
    pub fn note_peer_addr(&self, path: &str, addr: SocketAddr) {
        let seg: Vec<&str> = path.split('/').filter(|x| !x.is_empty()).collect();
        // `/session/register` 还没分配 sid，跳过（否则会给 key "register" 记一个
        // 永无人读的地址，掩盖"这个 sid 真的没连过"）。
        if seg.len() >= 2 && seg[0] == "session" && seg[1] != "register" {
            self.record_remote_addr(seg[1], addr);
        }
    }

    /// 记录某会话的 TCP 对端地址（幂等；后写覆盖，对端重连时取最新）。
    pub fn record_remote_addr(&self, sid: &str, addr: SocketAddr) {
        self.remote_addrs.lock().insert(sid.to_string(), addr);
        if let Some(sess) = self.sessions.lock().get_mut(sid) {
            sess.remote_addr = Some(addr);
        }
    }

    /// 对端会话的 TCP 对端地址。
    ///
    /// SFU 用它把浏览器的 `.local` 候选改写成语义正确的字面 IP：浏览器侧的
    /// mDNS 遮蔽让 ICE 无从解析（Chrome 的应答用了 DNS 压缩指针，webrtc-mdns
    /// 0.17.2 按字面名匹配不到），而 TCP 对端地址是不变的物理事实。
    pub fn peer_remote_addr(&self, sid: &str) -> Option<SocketAddr> {
        let peer = self.counterpart(sid)?;
        let from_sessions = self.sessions.lock().get(&peer)?.remote_addr;
        if from_sessions.is_some() {
            return from_sessions;
        }
        self.remote_addrs.lock().get(&peer).copied()
    }

    /// 直接登记本方地址（SFU 侧没有 TCP 对端，用它填绑定的真实 IP）。
    pub fn set_remote_addr(&self, sid: &str, addr: SocketAddr) {
        self.record_remote_addr(sid, addr);
    }

    /// 记录浏览器 HTTP 请求头 `Host` 中的字面 IP（例如 `120.48.95.95:8083` -> `120.48.95.95`），
    /// 供 `--bind 0.0.0.0` 或云服务器 EIP 1:1 NAT 下自动回填 SFU 的可达候选 IP。
    pub fn note_host_header(&self, host_hdr: &str) {
        let host_part = if let Some(rest) = host_hdr.strip_prefix('[') {
            rest.split(']').next().unwrap_or(host_hdr)
        } else {
            host_hdr.split(':').next().unwrap_or(host_hdr)
        };
        if let Ok(ip) = host_part.trim().parse::<IpAddr>() {
            if !ip.is_unspecified() {
                *self.inferred_host_ip.lock() = Some(ip);
            }
        }
    }

    /// 本会话产生的 ICE candidate 里 `.local` 主机名对应的真实字面 IP。
    ///
    /// 浏览器与 SFU 的候选都可能是 mDNS 遮蔽的 `<uuid>.local`：
    /// - 浏览器侧（Chrome）恒为 `<uuid>.local`；
    /// - SFU 侧（webrtc-rs `QueryAndGather`）同样是 `.local` 或内网网卡 IP。
    ///
    /// 浏览器侧换成它自己的真实 IP（TCP 对端地址，`note_peer_addr` 记下的）；
    /// SFU 侧优先用显式登记的非 `0.0.0.0` 地址，若绑定了 `0.0.0.0`（unspecified），
    /// 则自动回落到 `QM_PUBLIC_IP` 或浏览器 HTTP `Host` 头里访问网关的目标 IP。
    pub fn own_candidate_addr(&self, sid: &str) -> Option<IpAddr> {
        let role = self
            .sessions
            .lock()
            .get(sid)
            .map(|s| s.role.clone())
            .unwrap_or_default();
        let recorded = self
            .sessions
            .lock()
            .get(sid)
            .and_then(|s| s.remote_addr)
            .map(|a| a.ip())
            .or_else(|| self.remote_addrs.lock().get(sid).map(|a| a.ip()));

        if role == "sfu" {
            if let Ok(pub_ip) = std::env::var("QM_PUBLIC_IP") {
                if let Ok(ip) = pub_ip.trim().parse::<IpAddr>() {
                    if !ip.is_unspecified() {
                        return Some(ip);
                    }
                }
            }
            if let Some(ip) = recorded {
                if !ip.is_unspecified() {
                    // 若客户端通过公网 IP 访问（Host 头为公网 IP），而 SFU 登记的是私有 IP，优先用客户端访问的 Host IP
                    if let Some(host_ip) = *self.inferred_host_ip.lock() {
                        let rec_is_priv = match ip {
                            IpAddr::V4(v4) => v4.is_private() || v4.is_loopback(),
                            IpAddr::V6(v6) => v6.is_loopback(),
                        };
                        let host_is_pub = match host_ip {
                            IpAddr::V4(v4) => !v4.is_private() && !v4.is_loopback() && !v4.is_unspecified(),
                            IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified(),
                        };
                        if rec_is_priv && host_is_pub {
                            return Some(host_ip);
                        }
                    }
                    return Some(ip);
                }
            }
            return *self.inferred_host_ip.lock();
        }
        recorded.filter(|ip| !ip.is_unspecified())
    }

    /// 取走（清空）本会话未投递的 ICE candidate —— 投递完就别再重发。
    pub fn take_local_ice(&self, sid: &str) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        if let Some(s) = self.sessions.lock().get_mut(sid) {
            s.local_ice.append(&mut out);
        }
        out
    }

    /// 本会话已收到的对端 ICE candidate 数（报告用）。
    pub fn local_ice_count(&self, sid: &str) -> u32 {
        self.sessions
            .lock()
            .get(sid)
            .map(|s| s.local_ice.len() as u32)
            .unwrap_or(0)
    }

    /// 同房间对端（浏览器）持有的 SDP —— SFU 侧读内存，不用给自己发 HTTP。
    ///
    /// Hub 模式：SFU 按 browser sid 直接寻址。浏览器提交的 offer 存在
    /// **浏览器自己**的 `local_sdp` 桶里，SFU 直接读该桶即可，不再经 counterpart
    /// （N:N 下 counterpart 只认第一个，永远配对不上）。入参 `sid` 就是 browser
    /// 的 sid。
    pub fn peer_sdp(&self, sid: &str) -> Option<(String, String)> {
        self.sessions.lock().get(sid).and_then(|s| s.local_sdp.clone())
    }

    /// 同房间对端（浏览器）已提交的 ICE candidate（SDP 原文）。
    ///
    /// Hub 模式：SFU 按 browser sid 直接读浏览器**自己**的 `local_ice` 桶。
    pub fn peer_ice(&self, sid: &str) -> Vec<serde_json::Value> {
        self.sessions
            .lock()
            .get(sid)
            .map(|s| s.local_ice.clone())
            .unwrap_or_default()
    }

    /// 发布本会话的键值元数据（`PUT /session/{sid}/meta`）。
    ///
    /// SFU 侧用它把「媒体开始写样本的墙钟时间」写进去；浏览器读完就能算出
    /// 端到端延迟 = 本机收到第一个远端帧的时刻 −（该时间 + 本机到 SFU 的
    /// HTTP 往返偏移）。网关只搬 JSON，不理解语义。
    pub fn set_meta(&self, sid: &str, meta: serde_json::Value) -> bool {
        match self.sessions.lock().get_mut(sid) {
            Some(s) if meta.is_object() => {
                s.meta = meta.as_object().unwrap().clone();
                s.touch();
                true
            }
            _ => false,
        }
    }

    /// 读本会话元数据。
    pub fn get_meta(&self, sid: &str) -> serde_json::Map<String, serde_json::Value> {
        self.sessions
            .lock()
            .get(sid)
            .map(|s| s.meta.clone())
            .unwrap_or_default()
    }

    /// 读同房间对端的元数据。
    pub fn peer_meta(&self, sid: &str) -> serde_json::Map<String, serde_json::Value> {
        let room = match self.sessions.lock().get(sid) {
            Some(s) => s.room.clone(),
            None => return serde_json::Map::new(),
        };
        match self.counterpart_by_room(&room, &sid) {
            Some(peer) => self
                .sessions
                .lock()
                .get(&peer)
                .map(|s| s.meta.clone())
                .unwrap_or_default(),
            None => serde_json::Map::new(),
        }
    }
}

/// 处理一次请求：`/session/*`、`GET /`（本地静态页）、`GET /healthz`、`/room/*`。
pub fn handle(state: &IceGatewayState, method: Method, path: &str, body: &[u8]) -> Response<String> {
    // 先做 body 大小硬上限 —— 256KB 足够装下 SDP + 大量 candidate，
    // 超出一定是异常（恶意大 body、无 JSON 的垃圾、或误用长消息）。
    if body.len() > MAX_HTTP_BODY_BYTES {
        return json_err(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("请求体 {} 字节超过上限 {} 字节", body.len(), MAX_HTTP_BODY_BYTES),
        );
    }
    if path == "/healthz" {
        return match method {
            m if m == Method::GET => {
                let v = serde_json::json!({
                    "ok": true,
                    "service": "ice-gateway",
                    "sessions": state.live_sessions(),
                    "page": PAGE_ROOT,
                    "note": "SDP/ICE 互换端点；媒体走 ICE 直连，本服务不经手任何媒体字节"
                });
                json_ok(v.to_string())
            }
            _ => json_err(StatusCode::METHOD_NOT_ALLOWED, "healthz 只支持 GET"),
        };
    }

    // 静态页：GET / 或 GET /interop/index.html（互通验证页）
    if method == Method::GET && (path == "/" || path == "/interop/index.html") {
        return serve_page();
    }
    // 完整 Web 视频会议室（对标 Jitsi Meet）：GET /meet 或 GET /room/index.html
    if method == Method::GET
        && (path == "/meet" || path == "/meet/" || path == "/web/room/index.html")
    {
        return serve_meet_page();
    }
    // Web SDK 模块静态托管：GET /sdk/<file>.js
    if method == Method::GET && path.starts_with("/sdk/") {
        return serve_sdk_asset(&path["/sdk/".len()..]);
    }

    let seg: Vec<&str> = path
        .split_terminator('/')
        .filter(|s| !s.is_empty())
        .collect();
    // `/room/*`：转发给信令路由器（同一套内网准入校验），无路由器则 502。
    if seg.first().copied() == Some("room") {
        return match &state.router {
            Some(r) => r.route(method.clone(), path, body),
            None => json_err(
                StatusCode::SERVICE_UNAVAILABLE,
                "本实例未挂载信令路由器，`/room/*` 不可用",
            ),
        };
    }

    // GET /sessions：全部会话（SFU 节点发现对端用）。
    if method == Method::GET && path == "/sessions" {
        return json_ok(serde_json::json!({
            "ok": true,
            "sessions": state.all_sessions(),
        }).to_string());
    }

    // 只有 `/session/...` 前缀属于本服务，其余一律 404。
    if seg.first().copied() != Some("session") || seg.len() < 2 {
        return json_err(StatusCode::NOT_FOUND, format!("不支持的路由：{method} {path}"));
    }
    let rest = &seg.as_slice()[1..];
    match rest {
        ["register"] if method == Method::POST => register(state, body),
        [sid, "sdp"] if method == Method::POST => sdp_submit(state, sid, body),
        [sid, "sdp"] if method == Method::GET => sdp_fetch(state, sid),
        [sid, "ice"] if method == Method::POST => ice_submit(state, sid, body),
        [sid, "ice"] if method == Method::GET => ice_fetch(state, sid),
        [sid, "peer-ice"] if method == Method::GET => ice_peer_fetch(state, sid),
        [sid, "summary"] if method == Method::GET => summary(state, sid),
        [sid, "meta"] if method == Method::PUT => meta_set(state, sid, body),
        [sid, "meta"] if method == Method::GET => meta_get(state, sid),
        _ => json_err(StatusCode::NOT_FOUND, format!("不支持的路由：{method} {path}")),
    }
}

fn register(state: &IceGatewayState, body: &[u8]) -> Response<String> {
    let m: RegisterBody = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, format!("register 请求体解析失败：{e}")),
    };
    if m.room.trim().is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "room 不能为空");
    }
    if m.room.len() > MAX_IDENT_LEN {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("room 长度 {} 超过上限 {}", m.room.len(), MAX_IDENT_LEN),
        );
    }
    if m.role.len() > MAX_IDENT_LEN {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("role 长度 {} 超过上限 {}", m.role.len(), MAX_IDENT_LEN),
        );
    }
    let sid = state.register(&m.room, &m.role);
    let peers = state.counterpart(&sid).map(|p| vec![p]).unwrap_or_default();
    debug!(sid = %sid, room = %m.room, role = %m.role, "互通会话已登记");
    // 按 `config.ice` 签发浏览器可用的 ICE servers（含 QuickRelay 临时凭证）。
    // 密钥只存在于后端；浏览器拿到的是 HMAC-SHA1 派生的一次性 username/credential。
    let ice_servers = state.build_ice_servers_json(&sid);
    json_ok(
        serde_json::json!({
            "ok": true,
            "sid": sid,
            "room": m.room,
            "role": m.role,
            "peers": peers,
            "iceServers": ice_servers,
            "note": "会话已建立，请提交 SDP 与 ICE candidate",
        })
        .to_string(),
    )
}

/// 提交 SDP，返回对端已提交的 SDP（没有则为 null）。
fn sdp_submit(state: &IceGatewayState, sid: &str, body: &[u8]) -> Response<String> {
    let m: SdpBody = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, format!("sdp 请求体解析失败：{e}")),
    };
    let sdp = if let Some(t) = m.sdp.as_str() {
        t.to_string()
    } else if let Some(t) = m.sdp.get("sdp").and_then(serde_json::Value::as_str) {
        t.to_string()
    } else {
        return json_err(StatusCode::BAD_REQUEST, "sdp 必须是字符串或含 sdp 字段的对象");
    };
    if sdp.trim().is_empty() {
        return json_err(StatusCode::BAD_REQUEST, "SDP 不能为空");
    }
    if sdp.len() > MAX_SDP_BYTES {
        return json_err(
            StatusCode::BAD_REQUEST,
            format!("SDP 长度 {} 字节超过上限 {} 字节", sdp.len(), MAX_SDP_BYTES),
        );
    }
    let kind = m
        .sdp
        .get("type")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| "offer".to_string());

    // Hub 模式：SFU 写给本浏览器的 answer 存在本浏览器的 `peer_sdp` 桶里
    // （SFU 按 browser sid 直接寻址），不是对端桶的镜像。取 `peer_sdp` 桶即可，
    // 无需再经 counterpart —— N:N 下 counterpart 只认第一个，永远配不上。
    let peer_sdp = {
        let mut sessions = state.sessions.lock();
        let Some(s) = sessions.get_mut(sid) else {
            return json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"));
        };
        s.touch();
        s.local_sdp = Some((kind.clone(), sdp.clone()));
        s.peer_sdp.clone()
    };

    json_ok(
        serde_json::json!({
            "ok": true,
            "sid": sid,
            "own_kind": kind,
            "sdp": peer_sdp.as_ref().map(|(_, v)| v.clone()),
            "peer_kind": peer_sdp.as_ref().map(|(k, _)| k.clone()),
            "note": if peer_sdp.is_some() {
                "已提交，并对端 SDP 已返回"
            } else {
                "已提交，对端尚未提交 SDP（可用 GET /session/{sid}/sdp 轮询）"
            },
        })
        .to_string(),
    )
}

/// 拉取对端 SDP（轮询）：对端没提交时返回 200 + ok:false，方便循环重试。
///
/// Hub 模式：SFU 写给本浏览器的 answer 存在本浏览器的 `peer_sdp` 桶里，
/// 直接读该桶即可 —— 不经 counterpart（N:N 下 counterpart 只认第一个会话）。
fn sdp_fetch(state: &IceGatewayState, sid: &str) -> Response<String> {
    if state.sessions.lock().get(sid).is_none() {
        return json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"));
    }
    let peer_sdp = {
        let sessions = state.sessions.lock();
        sessions.get(sid).and_then(|s| s.peer_sdp.clone())
    };
    match peer_sdp {
        Some((kind, sdp)) => json_ok(
            serde_json::json!({ "ok": true, "sid": sid, "sdp": sdp, "kind": kind })
                .to_string(),
        ),
        None => json_ok(
            serde_json::json!({ "ok": false, "sid": sid, "note": "对端尚未提交 SDP" })
                .to_string(),
        ),
    }
}

/// 提交 ICE candidate，返回对端已提交的 candidate 列表。
fn ice_submit(state: &IceGatewayState, sid: &str, body: &[u8]) -> Response<String> {
    let m: IceBody = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, format!("ice 请求体解析失败：{e}")),
    };
    let candidate = match normalize_candidate(&m.candidate) {
        Ok(v) => v,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, e),
    };
    // 改写本方（`sid` 持有者）的 mDNS 主机名。浏览器侧的候选恒是
    // `<uuid>.local`，按它自己的 TCP 对端地址还原成字面 IP；SFU 侧的候选
    // 同样在 `ice_fetch` / `peer-ice` 出网时被 `rewrite_mdns_for` 改写。
    //
    // 顺序要求：`own_candidate_addr(sid)` 依赖 `handle_request` →
    // `note_peer_addr` 在本次请求路由前写下的 TCP 对端地址。
    let candidate = rewrite_ice_submit(state, sid, candidate);
    let (n, peer_candidates) = {
        let mut sessions = state.sessions.lock();
        let Some(s) = sessions.get_mut(sid) else {
            return json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"));
        };
        s.touch();
        // 硬上限：防止恶意客户端无限灌 candidate 撑爆内存
        if s.local_ice.len() >= MAX_ICE_CANDIDATES_PER_SESSION {
            return json_err(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "会话已达到 ICE candidate 上限 {}，忽略本条",
                    MAX_ICE_CANDIDATES_PER_SESSION
                ),
            );
        }
        s.local_ice.push(candidate);
        let n = s.local_ice.len() as u32;
        // Hub 模式：SFU 写给本浏览器的 candidate 存在本浏览器的 `peer_ice`
        // 桶里（SFU 按 browser sid 直接寻址）。直接读该桶，不经 counterpart。
        let peer_ice: Vec<serde_json::Value> = s.peer_ice.clone();
        (n, peer_ice)
    };
    debug!(sid = %sid, total = n, peer_candidates = peer_candidates.len(), "已收到 ICE candidate");
    // 回传的是 SFU 的 candidate。改写 mDNS/EIP 要依据 **SFU 自己的地址**，
    // 不是浏览器的地址 —— 找同房间的 SFU sid（先取本浏览器的 room）。
    let room_of = state
        .sessions
        .lock()
        .get(sid)
        .map(|s| s.room.clone())
        .unwrap_or_default();
    let sfu = if room_of.is_empty() {
        sid.to_string()
    } else {
        state.sfu_in_room(&room_of).unwrap_or_else(|| sid.to_string())
    };
    let peer_out = peer_candidates
        .iter()
        .map(|c| rewrite_mdns_for(state, &sfu, c))
        .collect::<Vec<_>>();
    json_ok(
        serde_json::json!({
            "ok": true,
            "sid": sid,
            "ice_candidates": n,
            "candidates": peer_out,
            "note": format!("已收下第 {n} 个 candidate"),
        })
        .to_string(),
    )
}

/// `ice_submit` 里的「按持有者自己的 TCP 对端地址改写 mDNS 主机名」一步。
///
/// 抽成函数是因为这一步有副作用要观测：改写成功与否决定了 SFU 能不能把
/// Chrome 的 `<uuid>.local` 候选对到真实 IP，是整个互通成败的分水岭。
/// 单元测试走这条函数，才能不依赖真实的 TCP 连接把「改写」和「原样透传」
/// 两种分支都覆盖到。
fn rewrite_ice_submit(
    state: &IceGatewayState,
    sid: &str,
    candidate: serde_json::Value,
) -> serde_json::Value {
    let c = candidate;
    let owner = state.sessions.lock().get(sid).map(|s| s.role.clone()).unwrap_or_default();
    if owner != "browser" {
        return c;
    }
    // 只对 `.local` 候选做地址还原；已经是字面 IP 的原样保留。
    if !c.get("candidate").and_then(|t| t.as_str()).map(|t| t.contains(".local")).unwrap_or(false) {
        return c;
    }
    if state.own_candidate_addr(sid).is_none() {
        tracing::warn!(sid = %sid, "浏览器候选是 .local，但没有记录到 TCP 对端地址，原样透传");
        return c;
    }
    let out = rewrite_mdns_for(state, sid, &c);
    if out != c {
        tracing::info!(
            sid = %sid,
            before = %c.get("candidate").and_then(|t| t.as_str()).unwrap_or("?"),
            after = %out.get("candidate").and_then(|t| t.as_str()).unwrap_or("?"),
            "已把浏览器 mDNS 候选改写为真实字面 IP（webrtc-rs 无法解析 Chrome 的 mDNS 应答）"
        );
    }
    out
}

/// 把一条 ICE candidate 里的 mDNS 主机名（`<uuid>.local`）或云端未映射内网 IP 换成可达的真实字面 IP。
///
/// `owner_sid` 是**该 candidate 的持有者**（不是调用方）：改写依据是对它自己
/// 的 TCP 对端地址或服务端可达地址。
fn rewrite_mdns_for(
    state: &IceGatewayState,
    owner_sid: &str,
    candidate: &serde_json::Value,
) -> serde_json::Value {
    let Some(text) = candidate.get("candidate").and_then(|t| t.as_str()) else {
        return candidate.clone();
    };
    let Some(addr) = state.own_candidate_addr(owner_sid) else {
        return candidate.clone();
    };
    let owner_role = state
        .sessions
        .lock()
        .get(owner_sid)
        .map(|s| s.role.clone())
        .unwrap_or_default();

    let rewritten = if text.contains(".local") {
        normalize_mdns_candidate(text, addr)
    } else if owner_role == "sfu" {
        // 云服务器 1:1 EIP NAT 场景：webrtc-rs 本地枚举出 VPC 内网 IP（如 172.16.x.x / 10.x.x.x）或 0.0.0.0，
        // 而公网浏览器通过 EIP（如 120.48.95.95）访问，此时把 SFU 的内网 host 候选改写为公网 EIP。
        let toks: Vec<&str> = text.split_whitespace().collect();
        let should_rewrite = if toks.len() >= 7 && toks[0].starts_with("candidate:") {
            match (toks[4].parse::<IpAddr>(), addr) {
                (Ok(cand_ip), target_ip) if cand_ip != target_ip => {
                    let cand_unreach = cand_ip.is_unspecified()
                        || match cand_ip {
                            IpAddr::V4(v4) => v4.is_private() || v4.is_loopback(),
                            IpAddr::V6(v6) => v6.is_loopback(),
                        };
                    let target_pub = match target_ip {
                        IpAddr::V4(v4) => !v4.is_private() && !v4.is_loopback() && !v4.is_unspecified(),
                        IpAddr::V6(v6) => !v6.is_loopback() && !v6.is_unspecified(),
                    };
                    cand_ip.is_unspecified() || (cand_unreach && target_pub)
                }
                _ => false,
            }
        } else {
            false
        };
        if should_rewrite {
            replace_candidate_host(text, addr)
        } else {
            text.to_string()
        }
    } else {
        text.to_string()
    };

    if rewritten == text {
        return candidate.clone();
    }
    let mut out = candidate.clone();
    out["candidate"] = serde_json::Value::String(rewritten);
    out
}

/// 拉取**本会话自己**已提交的 ICE candidate（`GET /session/{sid}/ice`）。
///
/// 注意：语义与 `GET /session/{sid}/sdp` **相反**（后者返回对端的 SDP）。这里
/// 返回调用方自己的桶，用途是调试与交叉核对——「我到底提交了几条、内容是什么」，
/// 以及确认网关已经把自己的 mDNS 主机名改写成字面 IP。
/// 要拿对端的 candidate：offerer 用 `GET /session/{sid}/peer-ice` 轮询，
/// answerer 用 `POST /session/{sid}/ice` 的返回值；SFU 与网关同进程时直接
/// 读 `IceGatewayState::peer_ice`。
///
/// 返回 200 + `ok:true`（列表可能为空），让前端可以放心轮询。
fn ice_fetch(state: &IceGatewayState, sid: &str) -> Response<String> {
    let (n, ice, role) = {
        let mut sessions = state.sessions.lock();
        let Some(s) = sessions.get_mut(sid) else {
            return json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"));
        };
        s.touch();
        (s.local_ice.len() as u32, s.local_ice.clone(), s.role.clone())
    };
    json_ok(
        serde_json::json!({
            "ok": true,
            "sid": sid,
            "role": role,
            "ice_candidates": n,
            "candidates": ice.into_iter()
                .map(|c| rewrite_mdns_for(state, sid, &c))
                .collect::<Vec<_>>(),
            "note": "本方自己已提交的 candidate（改写后的字面 IP 形式）",
        })
        .to_string(),
    )
}

/// 拉取**同房间对端**已提交的 ICE candidate（`GET /session/{sid}/peer-ice`）。
///
/// 语义与 `GET /session/{sid}/sdp` 完全一致：返回的是对端桶的副本。加这一条
/// 而不是把 `ice_fetch` 改成"返回对端"，是因为 `POST /ice` 的返回值本来就
/// 带对端 candidate；浏览器作为 offerer 时它的 `onicecandidate` 触发得比
/// SFU 产生 answer candidate 早得多，靠 POST 的返回值带不回来，必须自己轮询
/// —— 这就是这个端点存在的理由。返回 200 + `ok:true`（列表可能为空），
/// 对端尚未登记时 `note` 说明原因，前端可以放心轮询。
///
/// Hub 模式：SFU 写给本浏览器的 candidate 存在本浏览器的 `peer_ice` 桶里，
/// 直接读该桶即可 —— 不经 counterpart（N:N 下 counterpart 只认第一个会话）。
/// 改写 mDNS/EIP 要依据 **SFU 自己的地址**，用同房间的 SFU sid。
fn ice_peer_fetch(state: &IceGatewayState, sid: &str) -> Response<String> {
    let (room, n, ice) = {
        let mut sessions = state.sessions.lock();
        let Some(s) = sessions.get_mut(sid) else {
            return json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"));
        };
        s.touch();
        (s.room.clone(), s.peer_ice.len() as u32, s.peer_ice.clone())
    };
    let sfu = if room.is_empty() {
        sid.to_string()
    } else {
        state.sfu_in_room(&room).unwrap_or_else(|| sid.to_string())
    };
    json_ok(
        serde_json::json!({
            "ok": true,
            "sid": sid,
            "peer_sid": sfu,
            "peer_role": "sfu",
            "ice_candidates": n,
            "candidates": ice.into_iter()
                .map(|c| rewrite_mdns_for(state, &sfu, &c))
                .collect::<Vec<_>>(),
            "note": if n > 0 {
                format!("对端已提交 {n} 条 candidate")
            } else {
                "对端已登记但还没提交 candidate".to_string()
            },
        })
        .to_string(),
    )
}

#[derive(Debug, Deserialize)]
struct MetaBody {
    meta: serde_json::Value,
}

/// 提交本方元数据（键值 JSON），返回对端已发布的元数据。
fn meta_set(state: &IceGatewayState, sid: &str, body: &[u8]) -> Response<String> {
    let m: MetaBody = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return json_err(StatusCode::BAD_REQUEST, format!("meta 请求体解析失败：{e}")),
    };
    if state.set_meta(sid, m.meta) {
        json_ok(
            serde_json::json!({
                "ok": true,
                "sid": sid,
                "peer": state.peer_meta(sid),
                "note": "已发布本方元数据",
            })
            .to_string(),
        )
    } else {
        json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"))
    }
}

/// 读取本会话的元数据（含对端的）。
fn meta_get(state: &IceGatewayState, sid: &str) -> Response<String> {
    if state.sessions.lock().get(sid).is_none() {
        return json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"));
    }
    json_ok(
        serde_json::json!({
            "ok": true,
            "sid": sid,
            "own": state.get_meta(sid),
            "peer": state.peer_meta(sid),
        })
        .to_string(),
    )
}

/// 会话快照（本方 + 对端）。
fn summary(state: &IceGatewayState, sid: &str) -> Response<String> {
    // `counterpart_by_room` 会拿 rooms + sessions 两把锁，所以这里先取快照再放锁。
    let snapshot: Option<(SessionSummary, String)> = {
        let sessions = state.sessions.lock();
        sessions.get(sid).map(|s| (s.summary(), s.room.clone()))
    };
    let Some((session, room)) = snapshot else {
        return json_err(StatusCode::NOT_FOUND, format!("未知会话：{sid}"));
    };
    let peer = state
        .counterpart_by_room(&room, sid)
        .and_then(|p| state.sessions.lock().get(&p).map(Session::summary));
    json_ok(
        serde_json::json!({
            "ok": true,
            "session": session,
            "peer": peer,
        })
        .to_string(),
    )
}

/// 托管本地静态验证页；磁盘存在则优先读磁盘（便于热改调试），缺失时回退到编译期内置版本，保证单二进制发布开箱即用。
fn serve_page() -> Response<String> {
    let html = std::fs::read_to_string(PAGE_ROOT)
        .unwrap_or_else(|_| include_str!("../../../web/interop/index.html").to_string());
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/html; charset=utf-8")
        .body(html)
        .unwrap()
}

/// 托管对标 Jitsi Meet 的完整 Web 视频会议室；同样支持磁盘热覆盖 + 单二进制内置回退。
pub fn serve_meet_page() -> Response<String> {
    let html = std::fs::read_to_string(MEET_PAGE_ROOT)
        .unwrap_or_else(|_| include_str!("../../../web/room/index.html").to_string());
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/html; charset=utf-8")
        .body(html)
        .unwrap()
}

/// 托管 `web/sdk/*.js` ES Module 脚本（磁盘优先 + 编译期内置回退）。
pub fn serve_sdk_asset(name: &str) -> Response<String> {
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return json_err(StatusCode::BAD_REQUEST, "非法脚本路径");
    }
    let disk_path = format!("{SDK_ROOT}/{name}");
    let content = std::fs::read_to_string(&disk_path).ok().or_else(|| match name {
        "quickmeet-sdk.js" => Some(include_str!("../../../web/sdk/quickmeet-sdk.js").to_string()),
        "virtual-bg.js" => Some(include_str!("../../../web/sdk/virtual-bg.js").to_string()),
        "cv-overlay.js" => Some(include_str!("../../../web/sdk/cv-overlay.js").to_string()),
        "e2ee.js" => Some(include_str!("../../../web/sdk/e2ee.js").to_string()),
        _ => None,
    });
    match content {
        Some(js) => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/javascript; charset=utf-8")
            .body(js)
            .unwrap(),
        None => json_err(StatusCode::NOT_FOUND, format!("未找到 SDK 脚本：{name}")),
    }
}

fn json_ok(body: String) -> Response<String> {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .body(body)
        .unwrap()
}

fn json_err(status: StatusCode, message: impl AsRef<str>) -> Response<String> {
    let note = message.as_ref().to_string();
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(serde_json::json!({ "ok": false, "note": note }).to_string())
        .unwrap()
}

/// 启动 ICE 网关（只绑定配置的内网 IPv4 地址，Ctrl+C 优雅退出）。
///
/// 端口：`信令端口 + 2`，保证与信令 8081、媒体 8080 错开（Epic 约束 3）。
/// 验证页默认地址：`http://127.0.0.1:8083/`。
pub async fn start_gateway(state: Arc<IceGatewayState>) -> QmResult<()> {
    let host = state.bind_host.clone();
    let port = state.listen_port();
    let addr = SocketAddr::new(
        host.parse::<IpAddr>()
            .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        port,
    );
    tracing::info!(%host, %port, "ICE 网关启动（SDP/ICE 互换 + 本地静态页）");

    // 会话回收：30s 扫一次，300s 空闲即回收（避免长跑内存累积）。
    let reaper = state.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let _ = reaper.reap_expired();
        }
    });

    let server = hyper::Server::bind(&addr).serve(hyper::service::make_service_fn({
        let state = state.clone();
        // `make_service_fn` 把 `&AddrStream` 交给闭包，`remote_addr()` 就是 TCP
        // 对端地址 —— 这是 hyper 官方文档给的写法，比从 Request extensions 里挖
        // `LocalPeerAddr`（那个类型藏在 `client` 特性后面）可靠得多。
        move |conn: &hyper::server::conn::AddrStream| {
            let state = state.clone();
            let peer_addr = conn.remote_addr();
            async move {
                Ok::<_, Error>(hyper::service::service_fn(
                    move |req: Request<hyper::Body>| {
                        handle_request(state.clone(), peer_addr, req)
                    },
                ))
            }
        }
    }));
    tokio::select! {
        r = server => r.map_err(|e| Error::signaling(e.to_string()))?,
        _ = tokio::signal::ctrl_c() => { tracing::info!("收到 Ctrl+C，ICE 网关退出"); }
    }
    Ok(())
}

/// 请求处理：读取 body → 路由 → 转成 hyper 响应（与 `SignalHttp` 同构）。
async fn handle_request(
    state: Arc<IceGatewayState>,
    peer_addr: SocketAddr,
    req: Request<hyper::Body>,
) -> QmResult<Response<hyper::Body>> {
    // `peer_addr` 由 `make_service_fn` 从 `AddrStream::remote_addr()` 取来，
    // 是 TCP 对端的真实地址 —— 在路由前登记，供 mDNS 候选改写使用。
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    // JWT 预校验：IceGateway 只对自己的 `/session/*` 路径校验。
    // `/room/*` 路径会转发给 SignalRouter，它自己有一套校验器，避免双重校验。
    let is_session_route = path.starts_with("/session/");
    if is_session_route {
        let auth_hdr = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if let Err(e) = state.verify_auth(&auth_hdr) {
            return Ok(Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header("content-type", "application/json")
                .body(hyper::Body::from(
                    serde_json::json!({"ok":false,"error":format!("JWT 鉴权失败：{e}")}).to_string(),
                ))
                .map_err(|e| Error::signaling(e.to_string()))?);
        }
    }
    // Content-Length 预检：避免把已知超限的 body 读进内存。
    if let Some(len) = req.headers().get("content-length").and_then(|v| v.to_str().ok()) {
        if let Ok(n) = len.parse::<usize>() {
            if n > MAX_HTTP_BODY_BYTES {
                return Ok(Response::builder()
                    .status(StatusCode::PAYLOAD_TOO_LARGE)
                    .header("content-type", "application/json")
                    .body(hyper::Body::from(
                        serde_json::json!({"ok":false,"error":"content-length too large"}).to_string(),
                    ))
                    .map_err(|e| Error::signaling(e.to_string()))?);
            }
        }
    }
    if let Some(host_hdr) = req.headers().get("host").and_then(|v| v.to_str().ok()) {
        state.note_host_header(host_hdr);
    }
    state.note_peer_addr(&path, peer_addr);
    let bytes = hyper::body::to_bytes(req.into_body())
        .await
        .map_err(|e| Error::signaling(format!("请求体读取失败：{e}")))?;
    let resp = handle(&state, method, &path, bytes.as_ref());
    let content_type = resp
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap_or("application/json").to_string())
        .unwrap_or_else(|| "application/json".to_string());
    Ok(Response::builder()
        .status(resp.status())
        .header("content-type", content_type)
        .body(hyper::Body::from(resp.into_body()))
        .map_err(|e| Error::signaling(e.to_string()))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> IceGatewayState {
        IceGatewayState::new(None)
    }

    fn post(state: &IceGatewayState, path: &str, body: &[u8]) -> Response<String> {
        handle(state, Method::POST, path, body)
    }

    fn get(state: &IceGatewayState, path: &str) -> Response<String> {
        handle(state, Method::GET, path, &[])
    }

    fn j(body: &str) -> serde_json::Value {
        serde_json::from_str(body).unwrap()
    }

    fn register(state: &IceGatewayState, room: &str, role: &str) -> String {
        let r = post(state, "/session/register", format!("{{\"room\":\"{room}\",\"role\":\"{role}\"}}").as_bytes());
        assert_eq!(r.status(), StatusCode::OK, "{r:?}");
        j(&r.into_body())["sid"].as_str().unwrap().to_string()
    }

    #[test]
    fn session_handshake_exchanges_sdp_and_candidates() {
        let state = state();
        let sid_a = register(&state, "interop-1", "browser");
        let _sid_b = register(&state, "interop-1", "sfu");
        assert_eq!(state.live_sessions(), 2);

        // 缺字段 / 空值都明确 400，未知会话 404。
        let r = post(&state, &format!("/session/{sid_a}/sdp"), b"{\"sdp\":null}");
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "缺少 sdp 应报 400");
        assert_eq!(
            post(&state, "/session/nope/sdp", b"{\"sdp\":\"x\"}").status(),
            StatusCode::NOT_FOUND
        );

        // A（浏览器）先发 offer：此时 SFU 还没回 answer，返回 null（轮询模式）。
        let sdp_a = "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n";
        let body = serde_json::json!({"sdp": sdp_a, "type": "offer"});
        let r = post(&state, &format!("/session/{sid_a}/sdp"), body.to_string().as_bytes());
        assert_eq!(r.status(), StatusCode::OK);
        let v = j(&r.into_body());
        assert_eq!(v["ok"], true);
        assert_eq!(v["own_kind"], "offer");
        assert!(v["sdp"].is_null(), "对端未提交时应为 null");

        // GET 轮询同样拿不到（SFU 还没写 answer）。
        assert_eq!(j(&get(&state, &format!("/session/{sid_a}/sdp")).into_body())["ok"], false);

        // SFU 侧：同进程直接读 A 的 offer（按 sid 直接寻址，不经 counterpart）。
        let (_, offer_text) = state.peer_sdp(&sid_a).expect("应能读到浏览器的 offer");
        assert!(offer_text.contains("UDP/TLS/RTP/SAVPF"));

        // SFU 回 answer：写给**这个 browser** 的 `peer_sdp` 桶，A 立刻能通过轮询拿到。
        state.set_peer_sdp(&sid_a, "answer", "v=0\r\no=- answer".to_string());
        let v = j(&get(&state, &format!("/session/{sid_a}/sdp")).into_body());
        assert_eq!(v["ok"], true);
        assert_eq!(v["kind"], "answer");
        assert!(v["sdp"].as_str().unwrap().contains("answer"));

        // SFU 写给 A 的 candidate 直接进 A 的 `peer_ice` 桶；A POST 自己的
        // candidate 时，网关把该桶原样回传。
        state.add_peer_ice(
            &sid_a,
            serde_json::json!({"candidate": "candidate:1 1 udp 2130706431 127.0.0.1 1 typ host"}),
        );
        let c2 = serde_json::json!({"candidate": "candidate:2 1 udp 2130706431 127.0.0.1 2 typ host"});
        let r = post(&state, &format!("/session/{sid_a}/ice"), c2.to_string().as_bytes());
        let v = j(&r.into_body());
        assert_eq!(v["ice_candidates"], 1, "本方桶里只有自己的 1 条");
        assert_eq!(v["candidates"].as_array().unwrap().len(), 1, "应回传对端 candidate");

        // A 轮询 peer-ice 也能拿到 SFU 写给它的 candidate。
        let v = j(&get(&state, &format!("/session/{sid_a}/peer-ice")).into_body());
        assert_eq!(v["peer_role"], "sfu");
        assert_eq!(v["ice_candidates"], 1);

        // 汇总视图。
        let s = j(&get(&state, &format!("/session/{sid_a}/summary")).into_body());
        assert_eq!(s["session"]["ice_candidates"], 1);
        assert_eq!(s["session"]["sdp_bytes"], sdp_a.len());

        // 边界：空 candidate / 空 room 都拒绝。
        assert_eq!(
            post(&state, &format!("/session/{sid_a}/ice"), b"{\"candidate\":\"  \"}").status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post(&state, "/session/register", b"{}").status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn healthz_reports_session_count() {
        let state = state();
        let v: serde_json::Value = serde_json::from_str(&get(&state, "/healthz").into_body()).unwrap();
        assert_eq!(v["sessions"], 0);
        assert_eq!(v["service"], "ice-gateway");
        register(&state, "r1", "browser");
        register(&state, "r2", "browser");
        let v: serde_json::Value = serde_json::from_str(&get(&state, "/healthz").into_body()).unwrap();
        assert_eq!(v["sessions"], 2);
        let sessions = j(&get(&state, "/sessions").into_body());
        assert_eq!(sessions["sessions"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn unknown_paths_return_404_or_502() {
        let state = state();
        assert_eq!(get(&state, "/nope").status(), StatusCode::NOT_FOUND);
        assert_eq!(
            post(&state, "/session/register", b"{}").status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post(&state, "/session/register", b"{}").status(),
            StatusCode::BAD_REQUEST
        );
        // 未挂路由器时 `/room/*` 明确报 502，不静默 404。
        assert_eq!(
            get(&state, "/room/x/join").status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn room_routes_are_forwarded_to_signaling_router() {
        // 准入白名单加上本机回环，才能接受 127.0.0.1 的 join。
        let cfg = qm_common::AppConfig {
            network: qm_common::config::NetworkConfig {
                cidrs: vec!["127.0.0.0/8".to_string(), "192.168.0.0/24".to_string()],
                bind_host: "127.0.0.1".to_string(),
            },
            ..Default::default()
        };
        let state = IceGatewayState::new(Some(Arc::new(SignalRouter::new(Arc::new(cfg)))));
        let join = br#"{"peer":"127.0.0.1:54321","peer_id":"b1"}"#;
        assert_eq!(post(&state, "/room/m/join", join).status(), StatusCode::OK);
        // 内网准入校验被继承：公网 peer 被拒。
        assert_eq!(
            post(&state, "/room/m/join", br#"{"peer":"8.8.8.8:1"}"#).status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(get(&state, "/room/m/peers").status(), StatusCode::OK);
    }

    #[test]
    fn counterpart_is_the_other_session_in_the_same_room() {
        let state = state();
        let a = register(&state, "room-a", "browser");
        let other_room = register(&state, "room-b", "browser");
        // 不同房间的会话互不配对。
        assert!(state.counterpart(&a).is_none(), "独自在房间的会话没有对端");
        assert!(state.counterpart(&other_room).is_none());
        let c = register(&state, "room-a", "sfu");
        assert_eq!(state.counterpart(&c).as_deref(), Some(a.as_str()));
        assert_eq!(state.counterpart(&a).as_deref(), Some(c.as_str()));
        assert!(state.counterpart("no-such-sid").is_none());
        assert!(state.counterpart_by_room("room-zzz", "x").is_none());
    }

    #[test]
    fn expired_sessions_are_reaped() {
        let state = state();
        let sid = register(&state, "r", "browser");
        assert_eq!(state.reap_expired(), 0, "刚登记的会话不应被回收");
        // 手工把活动时间拨回超时之外。
        {
            let mut g = state.sessions.lock();
            let s = g.get_mut(&sid).unwrap();
            s.last_active = Instant::now() - (SESSION_TTL + Duration::from_secs(1));
        }
        assert_eq!(state.reap_expired(), 1);
        assert_eq!(state.live_sessions(), 0);
        assert!(state.rooms.lock().is_empty(), "空房间应一并清理");
    }

    #[test]
    fn sfu_session_is_never_reaped() {
        // SFU 会话是网关侧常驻实体（进程自己 register 的），等浏览器 offer
        // 期间没有任何写入；若被 TTL 回收，浏览器隔一会儿才连就会发现
        // SFU 已不在房间，配对失败。
        let state = state();
        let br = register(&state, "r-sfu", "browser");
        let sf = register(&state, "r-sfu", "sfu");
        // 把两个会话的活动时间都拨到超时之外。
        {
            let mut g = state.sessions.lock();
            for sid in [&br, &sf] {
                g.get_mut(sid).unwrap().last_active =
                    Instant::now() - (SESSION_TTL + Duration::from_secs(60));
            }
        }
        assert_eq!(
            state.reap_expired(),
            1,
            "只有 browser 被回收，sfu 应保留"
        );
        let sessions = state.sessions.lock();
        assert!(sessions.contains_key(&sf), "SFU 会话不应被 TTL 回收");
        assert!(!sessions.contains_key(&br), "空闲 browser 仍应被回收");
    }

    #[test]
    fn peer_ice_returns_the_peer_bucket_not_the_callers() {
        // `GET /session/{sid}/ice` 返回本方自己的桶（浏览器提交的候选）；
        // `GET /session/{sid}/peer-ice` 返回 SFU 写给本浏览器的 `peer_ice` 桶。
        // Hub 模式：SFU 按 browser sid 直接寻址，不再经 counterpart —— 两个
        // 端点必须分开：浏览器是 offerer，SFU 的 candidate 比它的
        // `onicecandidate` 来得晚，只能靠这个轮询端点拿回来。
        let state = state();
        let br = register(&state, "room-p", "browser");
        let sf = register(&state, "room-p", "sfu");

        // 浏览器提交自己的 candidate → 写进 `local_ice` 桶。
        let post_ice = |sid: &str, cand: &str| -> serde_json::Value {
            let body = format!(
                r#"{{"candidate":{{"candidate":"{cand}","sdpMid":"0","sdpMLineIndex":0}}}}"#
            );
            let r = post(&state, &format!("/session/{sid}/ice"), body.as_bytes());
            assert_eq!(r.status(), StatusCode::OK, "{cand}");
            j(&r.into_body())
        };
        post_ice(&br, "candidate:1 1 udp 2113937151 192.168.0.7 59001 typ host");

        // SFU 写给这个浏览器的 candidate → 直接写进 browser 的 `peer_ice` 桶
        // （按 sid 直接寻址，不经 counterpart）。
        state.add_peer_ice(
            &br,
            serde_json::json!({
                "candidate": "candidate:2 1 udp 2130706431 192.168.0.7 60001 typ host",
                "sdpMid": "0",
                "sdpMLineIndex": 0,
            }),
        );

        // 浏览器视角：自己的桶里是 59001（GET /ice），对端桶里是 60001（peer-ice）。
        let own = j(&get(&state, &format!("/session/{br}/ice")).into_body());
        assert_eq!(
            own["candidates"][0]["candidate"].as_str().unwrap(),
            "candidate:1 1 udp 2113937151 192.168.0.7 59001 typ host"
        );
        let peer = j(&get(&state, &format!("/session/{br}/peer-ice")).into_body());
        assert_eq!(peer["peer_sid"].as_str().unwrap(), sf.as_str());
        assert_eq!(peer["peer_role"].as_str().unwrap(), "sfu");
        assert_eq!(peer["ice_candidates"].as_u64().unwrap(), 1);
        assert_eq!(
            peer["candidates"][0]["candidate"].as_str().unwrap(),
            "candidate:2 1 udp 2130706431 192.168.0.7 60001 typ host"
        );

        // SFU 侧内存读（同进程，不经 HTTP）：直接读浏览器自己的 `local_ice`。
        let sfu_view = state.peer_ice(&br);
        assert_eq!(sfu_view.len(), 1);
        assert!(sfu_view[0]["candidate"]
            .as_str()
            .unwrap()
            .contains("59001"));

        // 对方还没提交 candidate 时是 200 + 空列表（前端轮询友好），不报 404。
        let lonely = IceGatewayState::new(None);
        let lone = register(&lonely, "room-lone", "browser");
        let r = get(&lonely, &format!("/session/{lone}/peer-ice"));
        assert_eq!(r.status(), StatusCode::OK);
        let v = j(&r.into_body());
        assert_eq!(v["ok"].as_bool().unwrap(), true);
        assert_eq!(v["ice_candidates"].as_u64().unwrap(), 0);
        assert_eq!(v["candidates"].as_array().unwrap().len(), 0);

        // 未知会话 404，不伪装成空列表。
        assert_eq!(
            get(&state, "/session/nope/peer-ice").status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn browser_mdns_candidate_is_rewritten_to_the_tcp_peer_addr() {
        // 互通成败的分水岭：Chrome 的候选是 `<uuid>.local`，网关必须按它自己的
        // TCP 对端地址换成字面 IP。webrtc-ice 0.17.2 的 `find_remote_candidate`
        // 只读 `address()`，而 `set_ip()` 从不更新 `address`，所以 `.local`
        // 候选永远对不上 STUN success 的真实 IP。
        let state = state();
        let br = register(&state, "room-mdns", "browser");
        // 模拟 `handle_request` → `note_peer_addr`：浏览器连进来时记下真实地址。
        state.record_remote_addr(&br, "192.168.0.7:54321".parse().unwrap());

        let cand = "candidate:9 1 udp 2113937151 aa-11-22-33.local 59128 typ host generation 0 ufrag aB network-cost 999";
        let before = serde_json::json!({ "candidate": cand, "sdpMid": "0", "sdpMLineIndex": 0 });
        let out = rewrite_ice_submit(&state, &br, before);
        let text = out["candidate"].as_str().unwrap();
        assert!(text.contains("192.168.0.7"), "应替换成 TCP 对端地址，实际：{text}");
        assert!(!text.contains(".local"), "不应残留 mDNS 主机名，实际：{text}");
        assert!(text.contains("59128"), "端口不动，实际：{text}");
        assert_eq!(out["sdpMid"].as_str().unwrap(), "0", "非 candidate 字段原样保留");
        assert_eq!(out["sdpMLineIndex"].as_u64().unwrap(), 0);
    }

    #[test]
    fn rewrite_is_a_noop_for_non_mdns_and_non_browser_candidates() {
        let state = state();
        let br = register(&state, "room-norewrite", "browser");
        state.record_remote_addr(&br, "127.0.0.1:1".parse().unwrap());

        // 已经是字面 IP：原样返回。
        let lit = serde_json::json!({ "candidate": "candidate:1 1 udp 2130706431 10.0.0.5 5000 typ host", "sdpMid": "1", "sdpMLineIndex": 1 });
        assert_eq!(rewrite_ice_submit(&state, &br, lit.clone()), lit);

        // SFU 侧候选不由这条路径改写（走出网时的 `rewrite_mdns_for`）。
        let sf = register(&state, "room-norewrite", "sfu");
        let mdns = serde_json::json!({ "candidate": "candidate:1 1 udp 2130706431 zz.local 5000 typ host" });
        assert_eq!(rewrite_ice_submit(&state, &sf, mdns.clone()), mdns);

        // 没有 TCP 对端地址时 `.local` 候选原样透传（不猜地址）。
        let lonely = register(&state, "room-norewrite2", "browser");
        let out = rewrite_ice_submit(&state, &lonely, mdns);
        assert!(out["candidate"].as_str().unwrap().contains(".local"));

        // 非 `candidate:` 前缀的脏数据原样返回，不 panic。
        let garbage = serde_json::json!({ "candidate": "not-a-candidate" });
        assert_eq!(rewrite_ice_submit(&state, &br, garbage.clone()), garbage);
    }

    #[test]
    fn cloud_eip_host_header_rewrites_sfu_unspecified_and_private_candidates() {
        let state = state();
        let br = register(&state, "vp8", "browser");
        let sf = register(&state, "vp8", "sfu");
        state.set_remote_addr(&sf, "0.0.0.0:0".parse().unwrap());
        state.note_host_header("120.48.95.95:8083");

        // Hub 模式：SFU 写给这个 browser 的 candidate 存 browser 的 `peer_ice` 桶。
        state.add_peer_ice(
            &br,
            serde_json::json!({
                "candidate": "candidate:1 1 udp 2130706431 172.16.0.15 51234 typ host",
                "sdpMid": "0",
                "sdpMLineIndex": 0
            }),
        );
        let peer = j(&get(&state, &format!("/session/{br}/peer-ice")).into_body());
        let cand = peer["candidates"][0]["candidate"].as_str().unwrap();
        assert!(cand.contains("120.48.95.95"), "应自动替换为浏览器访问的公网 EIP，实际：{cand}");
        assert!(cand.contains("51234"), "UDP 端口保持不变");

        // 同时验证内置 /meet 与 /sdk/quickmeet-sdk.js 路由 200 返回
        assert_eq!(get(&state, "/meet").status(), StatusCode::OK);
        assert_eq!(get(&state, "/sdk/quickmeet-sdk.js").status(), StatusCode::OK);
    }

    fn state_with_ice(ice: Option<qm_common::IceSettings>) -> Arc<IceGatewayState> {
        Arc::new(IceGatewayState::new(None)).with_ice(ice)
    }

    #[test]
    fn register_downloads_turn_ephemeral_credentials_from_config() {
        let ice = qm_common::IceSettings {
            stun_urls: vec!["stun:120.48.95.95:3478".to_string()],
            turn_urls: vec!["turns:120.48.95.95:5349".to_string()],
            static_auth_secret:
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string(),
            ..Default::default()
        };
        let state = state_with_ice(Some(ice));
        let r = post(&state, "/session/register", br#"{"room":"pub","role":"browser"}"#);
        assert_eq!(r.status(), StatusCode::OK, "{r:?}");
        let body = r.into_body();
        // 密钥本身绝不泄漏到响应里。
        assert!(
            !body.contains("0123456789abcdef"),
            "static_auth_secret 不能出现在响应中"
        );
        let v = j(&body);
        let servers = v["iceServers"].as_array().unwrap();
        assert_eq!(servers.len(), 2, "应下发 1 个 STUN + 1 个 TURN");

        // STUN 不带凭证。
        assert_eq!(servers[0]["urls"][0], "stun:120.48.95.95:3478");
        assert!(servers[0].get("credential").is_none());

        // TURN 带 HMAC-SHA1 临时凭证：username = "{expiry}:{sid}"，credential 是 20 字节摘要。
        let sid = v["sid"].as_str().unwrap().to_string();
        let username = servers[1]["username"].as_str().unwrap().to_string();
        assert!(
            username.ends_with(&sid),
            "username 应以会话 sid 结尾，实际：{username}"
        );
        assert_eq!(
            servers[1]["urls"][0], "turns:120.48.95.95:5349",
            "TURN URL 原样下发"
        );
        let cred = servers[1]["credential"].as_str().unwrap();
        assert_eq!(cred.len(), 28, "HMAC-SHA1 base64 定长 28");
        assert!(cred.ends_with('='), "base64 填充位");
    }

    #[test]
    fn register_without_ice_returns_empty_ice_servers() {
        // 内网直连（`config.ice` 未配）时 iceServers 为空数组 —— 浏览器不接触公网 STUN/TURN。
        let state = Arc::new(state());
        let r = post(&state, "/session/register", br#"{"room":"lan","role":"browser"}"#);
        assert_eq!(r.status(), StatusCode::OK);
        let v = j(&r.into_body());
        let servers = v["iceServers"].as_array().unwrap();
        assert!(servers.is_empty(), "未配置 ICE 时应为空数组");
    }
}
