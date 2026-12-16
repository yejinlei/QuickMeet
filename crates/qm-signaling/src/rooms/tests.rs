use super::*;

    /// 固定时钟起点（所有时间断言都相对它）。
    const T0: i64 = 1_700_000_000;
    const M: i64 = 60;
    const H: i64 = 3600;

    fn peer(id: &str) -> PeerRef {
        PeerRef {
            id: id.to_string(),
            address: "192.168.0.10:5000".to_string(),
            ..Default::default()
        }
    }

    fn peer_pw(id: &str, pw: &str) -> PeerRef {
        let mut p = peer(id);
        p.password = Some(pw.to_string());
        p
    }

    fn mgr() -> RoomManager {
        RoomManager::with_fixed_time(Arc::new(qm_common::AppConfig::default()), T0)
    }

    fn create(m: &RoomManager, id: &str, host: Option<&str>) -> RResult<OpView> {
        m.create_room(&CreateRoom {
            room_id: id.to_string(),
            max_participants: Some(20),
            host: host.map(peer),
            ..Default::default()
        })
    }

    fn view(m: &RoomManager, room: &str) -> RoomView {
        m.room_view(room).unwrap()
    }

    fn evts(m: &RoomManager, room: &str) -> Vec<RoomEvent> {
        m.events_of(room).unwrap()
    }

    fn kinds(v: &OpView) -> Vec<EventKind> {
        v.events.iter().map(|e| e.kind).collect()
    }

    fn appt_req(room: &str, host: &str, starts: i64, dur: i64) -> ApptReq {
        ApptReq {
            title: "例会".to_string(),
            room_id: room.to_string(),
            host_id: host.to_string(),
            host_name: "张三".to_string(),
            starts_at: starts,
            duration_mins: dur,
            reminder_mins: 5,
            ..Default::default()
        }
    }

    // ── 创建 / 唯一性 ─────────────────────────────────────────────

    #[test]
    fn create_room_registers_host_and_is_unique() {
        let m = mgr();
        let v = create(&m, "m1", Some("host")).unwrap();
        assert_eq!(v.peers.len(), 1, "创建者应直接入会：{}", v.note);
        assert_eq!(v.peers[0].role, Role::Host);
        assert_eq!(v.peers[0].state, PeerState::Admitted);
        assert_eq!(v.state, Some(PeerState::Admitted));
        assert_eq!(kinds(&v), vec![EventKind::Created, EventKind::Joined]);
        // 房间 ID 全局唯一
        assert_eq!(
            create(&m, "m1", Some("other")).unwrap_err(),
            RoomError::Duplicate("m1".to_string())
        );
        // 重复创建不产生新事件（pending 队列应为空）
        assert!(m.take_pending_events().is_empty());
    }

    #[test]
    fn create_room_rejects_bad_params() {
        let m = mgr();
        let bad = [
            CreateRoom { room_id: "  ".to_string(), ..Default::default() },
            CreateRoom { room_id: "a/b".to_string(), ..Default::default() },
            CreateRoom { room_id: "x".to_string(), password: Some(String::new()), ..Default::default() },
            CreateRoom { room_id: "x".to_string(), max_participants: Some(MAX_PARTICIPANTS_CAP + 1), ..Default::default() },
            CreateRoom { room_id: "x".repeat(MAX_ROOM_ID + 1), ..Default::default() },
            CreateRoom { room_id: "x".to_string(), password: Some("p".repeat(MAX_PASSWORD_LEN + 1)), ..Default::default() },
        ];
        for r in bad {
            assert!(
                matches!(m.create_room(&r), Err(RoomError::Invalid(_))),
                "非法参数必须被拒绝：{r:?}"
            );
        }
        assert_eq!(m.memory_facts().rooms, 0, "校验失败不得留下房间");
    }

    // ── 密码 / 等候室 / 人数上限 ────────────────────────────────────

    #[test]
    fn password_enforced_both_ways() {
        let m = mgr();
        m.create_room(&CreateRoom {
            room_id: "m1".to_string(),
            password: Some("s3cret".to_string()),
            host: Some(peer("host")),
            max_participants: Some(20),
            ..Default::default()
        })
        .unwrap();
        // 错误密码 → 等候室
        let v = m.join("m1", &peer_pw("p2", "wrong")).unwrap();
        assert_eq!(v.state, Some(PeerState::Waiting));
        assert!(kinds(&v).contains(&EventKind::Waiting));
        // 正确密码 → 直接入会
        let v = m.join("m1", &peer_pw("p3", "s3cret")).unwrap();
        assert_eq!(v.state, Some(PeerState::Admitted));
        // 等候室的人带正确密码重试 → 直接放行（p2 是上一条错密码进入等候室的那个）
        let v = m.join("m1", &peer_pw("p2", "s3cret")).unwrap();
        assert_eq!(v.state, Some(PeerState::Admitted), "密码修正后应直接放行");
        assert!(kinds(&v).contains(&EventKind::Admitted));
        // 已入会者重复 join → Duplicate
        assert_eq!(m.join("m1", &peer("p3")).unwrap_err(), RoomError::Duplicate("p3".to_string()));
        // 新的等待者重复带错密码重试 → 继续等待，且不产生新事件
        let v = m.join("m1", &peer_pw("p4", "nope")).unwrap();
        assert_eq!(v.state, Some(PeerState::Waiting));
        let v = m.join("m1", &peer_pw("p4", "nope")).unwrap();
        assert_eq!(v.state, Some(PeerState::Waiting));
        assert!(v.events.is_empty(), "等待中的重试不得刷事件");
    }

    #[test]
    fn room_full_sends_to_waiting_then_admits_after_capacity_frees() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), max_participants: Some(2), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap();
        let v = m.join("m1", &peer("p2")).unwrap();
        assert_eq!(v.state, Some(PeerState::Waiting), "满员应进入等候室");
        assert_eq!(view(&m, "m1").waiting_count, 1);
        assert_eq!(view(&m, "m1").admitted_count, 2, "等候室不算已入会人数");
        // 仍然满员
        let v = m.join("m1", &peer("p3")).unwrap();
        assert_eq!(v.state, Some(PeerState::Waiting), "仍然满员");
        // 释放一个席位后，主持人可以批准等候室的人进来
        m.kick_peer("m1", &peer("host"), "p1").unwrap();
        let v = m.approve_peer("m1", &peer("host"), "p2").unwrap();
        assert!(kinds(&v).contains(&EventKind::Admitted));
        assert_eq!(view(&m, "m1").admitted_count, 2);
        // 房间已满时不能批准
        let v = m.join("m1", &peer("p4")).unwrap();
        assert_eq!(v.state, Some(PeerState::Waiting));
        assert!(matches!(m.approve_peer("m1", &peer("host"), "p4"), Err(RoomError::Invalid(_))));
    }

    #[test]
    fn host_approves_and_denies_waiting_peers() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), password: Some("pw".to_string()), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap(); // 无密码 → 等候
        m.join("m1", &peer("p2")).unwrap(); // 无密码 → 等候
        // 普通参会者不能审核
        m.join("m1", &peer_pw("p3", "pw")).unwrap();
        assert_eq!(m.approve_peer("m1", &peer("p3"), "p1").unwrap_err(), RoomError::Forbidden);
        assert_eq!(m.deny_peer("m1", &peer("p3"), "p1").unwrap_err(), RoomError::Forbidden);
        // 主持人批准
        let v = m.approve_peer("m1", &peer("host"), "p1").unwrap();
        assert!(kinds(&v).contains(&EventKind::Admitted));
        assert_eq!(view(&m, "m1").admitted_count, 3);
        // 主持人拒绝
        let v = m.deny_peer("m1", &peer("host"), "p2").unwrap();
        assert!(kinds(&v).contains(&EventKind::Declined));
        assert_eq!(view(&m, "m1").waiting_count, 0);
        // 已入会者不能被「批准」
        assert_eq!(m.approve_peer("m1", &peer("host"), "p1").unwrap_err(), RoomError::NotParticipant);
        // 已被拒绝的人重新 join 会再进等候室
        assert_eq!(m.join("m1", &peer("p2")).unwrap().state, Some(PeerState::Waiting));
        assert_eq!(view(&m, "m1").waiting_count, 1);
    }

    // ── 主持人权限 ─────────────────────────────────────────────────

    #[test]
    fn host_mutes_and_unmutes_peer() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap();
        // 普通参会者不能静音
        assert_eq!(m.mute_peer("m1", &peer("p1"), "host", true).unwrap_err(), RoomError::Forbidden);
        // 主持人静音 → mic_effective 立刻为 false（所有端一致）
        let v = m.mute_peer("m1", &peer("host"), "p1", true).unwrap();
        assert!(kinds(&v).contains(&EventKind::Muted));
        let p = v.peers.iter().find(|p| p.id == "p1").unwrap();
        assert!(!p.mic_effective);
        assert!(p.muted_by_host);
        // 本人开关开着也不算数
        m.set_media("m1", &peer("p1"), Some(true), None, None).unwrap();
        let peers = m.peers_of("m1").unwrap();
        let p = peers.iter().find(|p| p.id == "p1").unwrap();
        assert!(p.mic_on, "本人开关应为 on");
        assert!(!p.mic_effective, "被主持人静音时 mic_effective 必须为 false");
        // 取消静音
        let v = m.mute_peer("m1", &peer("host"), "p1", false).unwrap();
        assert!(kinds(&v).contains(&EventKind::Unmuted));
        let p = v.peers.iter().find(|p| p.id == "p1").unwrap();
        assert!(p.mic_effective);
        // 重复操作是幂等拒绝
        assert!(matches!(m.mute_peer("m1", &peer("host"), "p1", false), Err(RoomError::Invalid(_))));
        // 不存在的目标
        assert_eq!(m.mute_peer("m1", &peer("host"), "ghost", true).unwrap_err(), RoomError::NotParticipant);
    }

    #[test]
    fn mute_all_spares_the_host() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap();
        m.join("m1", &peer("p2")).unwrap();
        m.set_media("m1", &peer("p1"), Some(true), None, None).unwrap();
        m.set_media("m1", &peer("p2"), Some(true), None, None).unwrap();
        m.set_media("m1", &peer("host"), Some(true), None, None).unwrap();
        let v = m.mute_all("m1", &peer("host")).unwrap();
        let peers = m.peers_of("m1").unwrap();
        let host = peers.iter().find(|p| p.id == "host").unwrap();
        let p1 = peers.iter().find(|p| p.id == "p1").unwrap();
        let p2 = peers.iter().find(|p| p.id == "p2").unwrap();
        assert!(host.mic_effective, "全局静音不应静音主持人自己");
        assert!(!p1.mic_effective);
        assert!(!p2.mic_effective);
        assert_eq!(v.events.iter().filter(|e| e.kind == EventKind::Muted).count(), 2);
        // 再次全局静音是幂等的（没有新事件）
        let v = m.mute_all("m1", &peer("host")).unwrap();
        assert!(v.events.is_empty(), "已静音的不应重复发事件");
        // 普通参会者不能全局静音
        assert_eq!(m.mute_all("m1", &peer("p1")).unwrap_err(), RoomError::Forbidden);
    }

    #[test]
    fn kick_requires_host_and_rejects_self() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap();
        // 普通参会者不能移除别人
        assert_eq!(m.kick_peer("m1", &peer("p1"), "host").unwrap_err(), RoomError::Forbidden);
        // 不能移除自己
        assert!(matches!(m.kick_peer("m1", &peer("host"), "host"), Err(RoomError::Invalid(_))));
        // 主持人移除
        let v = m.kick_peer("m1", &peer("host"), "p1").unwrap();
        assert!(v.peers.iter().all(|p| p.id != "p1"));
        assert!(kinds(&v).iter().any(|k| *k == EventKind::Left));
        let log = evts(&m, "m1");
        let e = log.iter().find(|e| e.peer_id == "p1" && e.kind == EventKind::Left).unwrap();
        assert!(e.detail.contains("kicked"));
        // 被移除者再 join 可以重新进来
        assert_eq!(m.join("m1", &peer("p1")).unwrap().state, Some(PeerState::Admitted));
        // 移除不存在的人
        assert_eq!(m.kick_peer("m1", &peer("host"), "ghost").unwrap_err(), RoomError::NotParticipant);
    }

    #[test]
    fn role_management_is_host_only_and_layered() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap();
        m.join("m1", &peer("p2")).unwrap();
        // 只有主持人能改角色
        assert_eq!(m.set_role("m1", &peer("p1"), "p2", Role::CoHost).unwrap_err(), RoomError::Forbidden);
        // 主持人任命联席主持人
        let v = m.set_role("m1", &peer("host"), "p1", Role::CoHost).unwrap();
        assert!(kinds(&v).contains(&EventKind::RoleChanged));
        let p = v.peers.iter().find(|p| p.id == "p1").unwrap();
        assert_eq!(p.role, Role::CoHost);
        // 联席主持人可以管控普通参会者
        m.set_media("m1", &peer("p2"), Some(true), None, None).unwrap();
        let v = m.mute_peer("m1", &peer("p1"), "p2", true).unwrap();
        assert!(kinds(&v).contains(&EventKind::Muted));
        let v = m.kick_peer("m1", &peer("p1"), "p2").unwrap();
        assert!(v.peers.iter().all(|p| p.id != "p2"));
        // 联席主持人**不能**再任命联席主持人（防权限自我膨胀）
        m.join("m1", &peer("p3")).unwrap();
        assert_eq!(m.set_role("m1", &peer("p1"), "p3", Role::CoHost).unwrap_err(), RoomError::Forbidden);
        // 联席主持人不能动主持人
        assert_eq!(m.mute_peer("m1", &peer("p1"), "host", true).unwrap_err(), RoomError::Forbidden);
        assert_eq!(m.kick_peer("m1", &peer("p1"), "host").unwrap_err(), RoomError::Forbidden);
        // 不能转授主持人
        assert!(matches!(m.set_role("m1", &peer("host"), "p3", Role::Host), Err(RoomError::Invalid(_))));
        // 不能改自己的角色
        assert!(matches!(m.set_role("m1", &peer("host"), "host", Role::CoHost), Err(RoomError::Invalid(_))));
        // 不能改成同一个角色（幂等拒绝）
        assert!(matches!(m.set_role("m1", &peer("host"), "p1", Role::CoHost), Err(RoomError::Invalid(_))));
        // 撤销联席主持人
        let v = m.set_role("m1", &peer("host"), "p1", Role::Participant).unwrap();
        let p = v.peers.iter().find(|p| p.id == "p1").unwrap();
        assert_eq!(p.role, Role::Participant);
    }

    #[test]
    fn set_media_updates_only_changed_flags() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        let v = m.set_media("m1", &peer("host"), Some(true), Some(true), None).unwrap();
        assert_eq!(kinds(&v), vec![EventKind::MediaChanged]);
        assert_eq!(v.events[0].detail, "mic=on,cam=on");
        // 重复设置同样的值 → 不发事件
        assert!(matches!(m.set_media("m1", &peer("host"), Some(true), None, None), Err(RoomError::Invalid(_))));
        assert!(m.take_pending_events().is_empty());
        // 混合变化只报变化的项
        let v = m.set_media("m1", &peer("host"), None, Some(false), Some(true)).unwrap();
        assert_eq!(v.events[0].detail, "cam=off,screen=on");
        // 不在房间的参会者不能改媒体状态
        assert!(matches!(
            m.set_media("m1", &peer("ghost"), Some(true), None, None),
            Err(RoomError::NotInRoom)
        ));
        // 等候室参会者不能改媒体状态
        m.create_room(&CreateRoom { room_id: "m2".to_string(), password: Some("pw".to_string()), host: Some(peer("h2")), ..Default::default() })
            .unwrap();
        m.join("m2", &peer("w1")).unwrap();
        assert!(matches!(
            m.set_media("m2", &peer("w1"), Some(true), None, None),
            Err(RoomError::Invalid(_))
        ));
        // 快照同时给 mic_on 与 mic_effective，两端口径一致
        let peers = m.peers_of("m1").unwrap();
        let host = peers.iter().find(|p| p.id == "host").unwrap();
        assert!(host.mic_on && host.mic_effective && !host.cam_on && host.screen_share);
    }

    // ── 状态同步 ───────────────────────────────────────────────────

    #[test]
    fn event_seq_is_monotonic_and_room_log_is_ordered() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        let s1 = m.events_of("m1").unwrap()[0].seq;
        m.join("m1", &peer("p1")).unwrap();
        m.join("m1", &peer("p2")).unwrap();
        m.set_media("m1", &peer("p1"), Some(true), None, None).unwrap();
        let v = m.mute_peer("m1", &peer("host"), "p1", true).unwrap();
        let got: Vec<u64> = v.events.iter().map(|e| e.seq).collect();
        assert!(got.windows(2).all(|w| w[0] < w[1]), "事件 seq 必须严格递增：{got:?}");
        assert!(v.events.iter().all(|e| e.seq > s1), "跨操作 seq 必须全局递增");
        let log = m.events_of("m1").unwrap();
        assert!(log.windows(2).all(|w| w[0].seq < w[1].seq), "房间事件日志必须按 seq 升序");
        let ks: Vec<EventKind> = log.iter().map(|e| e.kind).collect();
        assert!(ks.contains(&EventKind::Created));
        assert!(ks.contains(&EventKind::Joined));
        assert!(ks.contains(&EventKind::MediaChanged));
        assert!(ks.contains(&EventKind::Muted));
        // 事件可序列化且 kind 是小写字符串
        let js = serde_json::to_string(&log[0]).unwrap();
        assert!(js.contains("\"kind\""), "kind 必须序列化为字符串：{js}");
    }

    #[test]
    fn pending_events_are_drained_per_response() {
        let m = mgr();
        let v = m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        let n1 = v.events.len();
        assert!(n1 >= 2, "创建应产生 Created + Joined：{n1}");
        // 响应已带走的不再排队
        assert!(m.take_pending_events().is_empty(), "事件随响应交付后队列应为空");
        let v1 = m.join("m1", &peer("p1")).unwrap();
        let v2 = m.join("m1", &peer("p2")).unwrap();
        let n2 = v1.events.len() + v2.events.len();
        assert_eq!(n2, 2, "两次 join 各一条事件");
        // 时间戳与固定时钟一致
        let both = [v1, v2];
        assert!(both.iter().all(|v| v.events.iter().all(|e| e.ts_unix == T0)));
    }

    // ── 资源回收（空房 5 分钟自动回收）──────────────────────────────

    #[test]
    fn grace_period_keeps_room_then_reclaims_it() {
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.grace_secs = 300;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.leave("m1", &peer("host")).unwrap();
        let f0 = m.memory_facts();
        assert_eq!(f0.rooms, 1, "空房在宽限期内必须保留（支持重连）");
        assert!(view(&m, "m1").reclaim_started);
        // 宽限期不到：不回收
        assert!(m.reap_expired_at(T0 + 200).is_empty());
        assert!(m.room_view("m1").is_ok(), "宽限期内房间仍可查询");
        // 宽限期刚到：仍保留（严格超过才回收）
        assert!(m.reap_expired_at(T0 + 299).is_empty());
        // 超过 300s：回收
        let gone = m.reap_expired_at(T0 + 301);
        assert_eq!(gone, vec!["m1".to_string()]);
        assert!(m.room_view("m1").is_err(), "回收后房间不可查询");
        let f = m.memory_facts();
        assert_eq!(
            f,
            MemoryFacts { rooms: 0, peers: 0, events: 0, appointments: 0 },
            "回收必须整体释放（无残留、无泄漏）：{f:?}"
        );
        // 事件里有 Destroyed（reason=grace_expired）
        let evs = m.take_pending_events();
        let e = evs.iter().find(|e| e.kind == EventKind::Destroyed).unwrap();
        assert!(e.detail.contains("grace_expired(300s)"), "回收原因必须可审计：{}", e.detail);
        // 真实 Instant 口径：宽限期从最后一次活动起算
        let mut cfg2 = qm_common::AppConfig::default();
        cfg2.room.grace_secs = 300;
        let m2 = RoomManager::new(Arc::new(cfg2));
        m2.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        let t0 = Instant::now();
        let until = m2.grace_until("m1").unwrap();
        assert!(until.is_none(), "仍有成员时不进入回收流程");
        m2.leave("m1", &peer("host")).unwrap();
        let until = m2.grace_until("m1").unwrap().expect("空房应有宽限截止");
        let left = (until - t0).as_secs();
        assert!(left <= 300 && left > 250, "宽限剩余应在 300s 内（实际 {left}s）");
    }

    #[test]
    fn reap_skips_rooms_with_members() {
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.grace_secs = 300;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        // 有人还在 → 不回收
        assert!(m.reap_expired_at(T0 + 10_000).is_empty());
        // 只有等候室人 → 也不回收（`admitted_count() == 0` 但房间仍在用）
        m.create_room(&CreateRoom { room_id: "m2".to_string(), password: Some("pw".to_string()), host: Some(peer("h2")), ..Default::default() })
            .unwrap();
        assert!(m.reap_expired_at(T0 + 10_000).is_empty());
        // 全部离开后才回收
        m.leave("m1", &peer("host")).unwrap();
        m.leave("m2", &peer("h2")).unwrap();
        let mut gone = m.reap_expired_at(T0 + 301);
        gone.sort();
        assert_eq!(gone, vec!["m1".to_string(), "m2".to_string()]);
        assert_eq!(m.memory_facts(), MemoryFacts::default());
    }

    #[test]
    fn destroy_room_releases_immediately() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap();
        let f0 = m.memory_facts();
        assert_eq!(f0.rooms, 1);
        // 普通参会者不能销毁
        assert_eq!(m.destroy_room("m1", &peer("p1")).unwrap_err(), RoomError::Forbidden);
        assert_eq!(m.memory_facts(), f0, "销毁失败不应改动状态");
        let v = m.destroy_room("m1", &peer("host")).unwrap();
        assert!(kinds(&v).contains(&EventKind::Destroyed));
        assert!(v.room.is_none() && v.peers.is_empty());
        assert_eq!(
            m.memory_facts(),
            MemoryFacts { rooms: 0, peers: 0, events: 0, appointments: 0 },
            "销毁必须立即释放"
        );
        // 销毁后房间号可以复用
        let v = create(&m, "m1", Some("host2")).unwrap();
        assert_eq!(v.room.as_ref().unwrap().id, "m1");
        // 已销毁的房间不可再操作
        m.destroy_room("m1", &peer("host2")).unwrap();
        match m.leave("m1", &peer("host")) {
            Err(RoomError::NotFound(id)) => assert_eq!(id, "m1"),
            other => panic!("销毁后离开应报 NotFound，实际 {other:?}"),
        }
        assert!(matches!(m.destroy_room("m1", &peer("host")), Err(RoomError::NotFound(_))));
    }

    #[test]
    fn event_log_is_bounded_by_max_events() {
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.max_events = 5;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        for i in 0..20u32 {
            let id = format!("p{i}");
            m.join("m1", &peer(&id)).unwrap();
            m.leave("m1", &peer(&id)).unwrap();
        }
        let evs = m.events_of("m1").unwrap();
        assert_eq!(evs.len(), 5, "事件队列必须按 room.max_events 截断");
        assert!(evs.windows(2).all(|w| w[0].seq < w[1].seq), "截断后仍保持 seq 顺序");
        // 房间 / 参会者计数不受事件截断影响
        let f = m.memory_facts();
        assert_eq!(f.rooms, 1);
        assert_eq!(f.peers, 1, "只有 host 还在");
        assert_eq!(f.events, 5);
    }

    #[test]
    fn activity_resets_the_grace_clock() {
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.grace_secs = 100;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.leave("m1", &peer("host")).unwrap(); // 空房 @ T0
        assert!(m.reap_expired_at(T0 + 99).is_empty());
        // 有人重新加入 → 活动时刻刷新，宽限期重新开始
        m.join("m1", &peer("back")).unwrap();
        let f = m.memory_facts();
        assert_eq!(f.peers, 1);
        m.set_fixed_time(T0 + 150);
        // 有人在场时不回收
        assert!(m.reap_expired_at(T0 + 199).is_empty(), "有人在场不得回收");
        // 重新变空后，宽限期从上一次真正的活动时刻（T0+150）起算
        m.leave("m1", &peer("back")).unwrap();
        assert!(m.reap_expired_at(T0 + 249).is_empty(), "宽限期未耗尽不得回收");
        let gone = m.reap_expired_at(T0 + 251);
        assert_eq!(gone, vec!["m1".to_string()]);
        assert_eq!(m.memory_facts(), MemoryFacts::default(), "回收后必须零残留");
    }

    #[test]
    fn leave_records_activity_and_not_in_room_is_rejected() {
        let m = mgr();
        match m.leave("ghost", &peer("p1")) {
            Err(RoomError::NotFound(id)) => assert_eq!(id, "ghost"),
            other => panic!("不存在的房间应报 NotFound，实际 {other:?}"),
        }
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        assert_eq!(m.leave("m1", &peer("ghost")).unwrap_err(), RoomError::NotInRoom);
        let v = m.leave("m1", &peer("host")).unwrap();
        assert!(v.room.as_ref().unwrap().reclaim_started, "全部离开后宽限期开始");
        assert!(v.room.as_ref().unwrap().last_activity_unix >= T0);
        assert!(v.room.as_ref().unwrap().password_set == false);
        assert!(matches!(m.leave("m1", &peer("host")), Err(RoomError::NotInRoom)));
    }

    // ── 状态同步延迟（Issue 强制约束 ≤100ms）────────────────────────

    #[test]
    fn sync_roundtrip_is_fast() {
        const N: u32 = 100;
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), max_participants: Some(0), ..Default::default() })
            .unwrap();
        let start = Instant::now();
        let mut total = Duration::ZERO;
        for i in 0..N {
            let id = format!("x{i}");
            m.join("m1", &peer(&id)).unwrap();
            total += start.elapsed();
            m.peers_of("m1").unwrap();
            total += start.elapsed();
            m.leave("m1", &peer(&id)).unwrap();
            total += start.elapsed();
        }
        let avg = total / (N * 3);
        let budget = Duration::from_millis(100);
        assert!(
            avg <= budget,
            "单次状态操作平均 {avg:?} 超过 100ms 预算（约束：状态同步延迟 ≤100ms）"
        );
    }

    // ── 会议预约（原 YEJ-111 并入）──────────────────────────────────

    #[test]
    fn appt_create_update_cancel_roundtrip() {
        let m = mgr();
        let a = m.create_appt(&appt_req("standup", "h1", T0 + H, 30)).unwrap();
        assert!(a.id.starts_with("appt-"));
        assert_eq!(a.ends_at, T0 + H + 30 * M);
        assert!(!a.room_exists);
        assert_eq!(a.status, ApptStatus::Scheduled);
        // 修改（重设会议室号与提醒）
        let mut patch = ApptPatch::default();
        patch.room_id = "standup2".to_string();
        patch.reminder_mins = Some(10);
        patch.title = "  ".to_string(); // 空标题忽略
        let b = m.update_appt(&a.id, &patch).unwrap();
        assert_eq!(b.room_id, "standup2");
        assert_eq!(b.reminder_mins, 10);
        assert_eq!(b.starts_at, T0 + H, "未传的字段保持原值");
        assert_eq!(b.title, "例会", "空字符串表示保持原值");
        // 密码：设置 + 清除
        let mut p2 = ApptPatch::default();
        p2.password = Some("abc".to_string());
        let b2 = m.update_appt(&a.id, &p2).unwrap();
        assert!(b2.password_set);
        assert!(!serde_json::to_string(&b2).unwrap().contains("abc"), "快照不得包含明文密码");
        let mut p3 = ApptPatch::default();
        p3.password = Some(String::new());
        assert!(!m.update_appt(&a.id, &p3).unwrap().password_set);
        // 受邀名单
        let mut p4 = ApptPatch::default();
        p4.invitees = vec![Invitee { display_name: "小王".to_string(), contact: "wang@local".to_string() }];
        let b4 = m.update_appt(&a.id, &p4).unwrap();
        assert_eq!(b4.invitees.len(), 1);
        // 取消
        let c = m.cancel_appt(&a.id, "临时有事").unwrap();
        assert_eq!(c.status, ApptStatus::Cancelled);
        assert_eq!(c.cancel_reason, "临时有事");
        // 已取消不能重复取消 / 修改
        assert!(matches!(m.cancel_appt(&a.id, "x"), Err(RoomError::Invalid(_))));
        assert!(matches!(m.update_appt(&a.id, &ApptPatch::default()), Err(RoomError::Invalid(_))));
        match m.appt("nope") {
            Err(RoomError::NotFound(id)) => assert_eq!(id, "nope"),
            other => panic!("不存在的预约应报 NotFound，实际 {other:?}"),
        }
        // 按时间范围查询（验收：按会议 ID 与时间范围可查）
        assert_eq!(m.list_appts(Some(T0), Some(T0 + 2 * H)).len(), 1);
        assert!(m.list_appts(Some(T0 + 3 * H), None).is_empty());
        assert_eq!(m.appts_of_room("standup2").len(), 1);
        assert_eq!(m.appts_of_room("standup").len(), 0);
        assert_eq!(m.memory_facts().appointments, 1);
        // 预约 id 自增不重复
        let a2 = m.create_appt(&appt_req("r2", "h2", T0 + 2 * H, 15)).unwrap();
        let a3 = m.create_appt(&appt_req("r3", "h3", T0 + 3 * H, 15)).unwrap();
        assert_ne!(a2.id, a3.id);
    }

    #[test]
    fn appt_conflict_rules_allow_room_reuse_across_time() {
        let m = mgr();
        // 同会议室号时间重叠 → 冲突
        let a = m.create_appt(&appt_req("m1", "h1", T0 + H, 60)).unwrap();
        assert!(matches!(
            m.create_appt(&appt_req("m1", "h2", T0 + H + 30 * M, 30)),
            Err(RoomError::Conflict(_))
        ));
        // 不同会议室号但同一主持人重叠 → 也冲突
        assert!(matches!(
            m.create_appt(&appt_req("m2", "h1", T0 + H + 30 * M, 15)),
            Err(RoomError::Conflict(_))
        ));
        // 首尾相接不算冲突（半开区间 [starts, ends)）
        assert!(m.create_appt(&appt_req("m1", "h2", T0 + H + 60 * M, 30)).is_ok());
        // 完全错开：会议室号可跨时间段复用
        assert!(m.create_appt(&appt_req("m1", "h3", T0 + 5 * H, 30)).is_ok());
        // 已取消的预约释放时段
        m.cancel_appt(&a.id, "x").unwrap();
        assert!(m.create_appt(&appt_req("m1", "h4", T0 + H + 5 * M, 20)).is_ok());
        // 修改后必须重跑冲突规则：把 m1 的一场晚一点的预约挪进 h2 占用段
        let t3 = m.create_appt(&appt_req("m1", "h9", T0 + H + 90 * M, 30)).unwrap();
        let mut patch = ApptPatch::default();
        patch.starts_at = Some(T0 + 2 * H);
        assert!(matches!(m.update_appt(&t3.id, &patch), Err(RoomError::Conflict(_))));
        // 失败的修改不得改动原预约
        assert_eq!(m.appt(&t3.id).unwrap().starts_at, T0 + H + 90 * M);
        // 修改会议室号也要重跑
        let mut patch2 = ApptPatch::default();
        patch2.room_id = "m1".to_string();
        assert!(matches!(
            m.update_appt(&m.create_appt(&appt_req("m9", "h9", T0 + 2 * H, 30)).unwrap().id, &patch2),
            Err(RoomError::Conflict(_))
        ));
        // 已开始不能修改 / 取消
        let l = m.create_appt(&appt_req("m4", "h5", T0, 30)).unwrap();
        m.set_fixed_time(T0 + M);
        assert!(matches!(m.update_appt(&l.id, &ApptPatch::default()), Err(RoomError::Invalid(_))));
        assert!(matches!(m.cancel_appt(&l.id, "x"), Err(RoomError::Invalid(_))));
    }

    #[test]
    fn appt_rejects_bad_params() {
        let m = mgr();
        let bad = [
            ApptReq { title: "  ".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 30, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 30, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: 0, duration_mins: 30, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 0, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 1, reminder_mins: 1, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 30, reminder_mins: 40, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 30, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: " ".to_string(), starts_at: T0 + H, duration_mins: 30, ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 30, invitees: vec![Invitee { display_name: " ".to_string(), contact: String::new() }], ..Default::default() },
            ApptReq { title: "x".to_string(), room_id: "m1".to_string(), host_id: "h".to_string(), host_name: "n".to_string(), starts_at: T0 + H, duration_mins: 30, max_participants: Some(MAX_PARTICIPANTS_CAP + 1), ..Default::default() },
        ];
        for r in bad {
            assert!(
                matches!(m.create_appt(&r), Err(RoomError::Invalid(_))),
                "参数非法的预约必须被拒绝：{r:?}"
            );
        }
        assert_eq!(m.memory_facts().appointments, 0);
    }

    #[test]
    fn tick_creates_room_reminds_dedups_and_destroys_after_ending() {
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.grace_secs = 300;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        let a = m
            .create_appt(&ApptReq {
                title: "周会".to_string(),
                room_id: "weekly".to_string(),
                host_id: "host".to_string(),
                host_name: "李四".to_string(),
                starts_at: T0 + H,
                password: None,
                duration_mins: 30,
                reminder_mins: 10,
                max_participants: Some(10),
                invitees: vec![Invitee { display_name: "小王".to_string(), contact: "wang@local".to_string() }],
            })
            .unwrap();

        // 提醒窗口之前：不提醒也不建房
        let r0 = m.tick_at(T0 + H - 11 * M);
        assert!(r0.reminders.is_empty() && r0.rooms_created.is_empty());
        // 会前 10 分钟：提醒触发一次
        let r1 = m.tick_at(T0 + H - 10 * M);
        assert_eq!(r1.reminders.len(), 1);
        assert_eq!(r1.reminders[0].lead_mins, 10);
        assert_eq!(r1.reminders[0].targets, vec!["host".to_string(), "wang@local".to_string()]);
        assert!(r1.rooms_created.is_empty(), "未到开始时间不应建房");
        // 去重：重复 tick 不再提醒
        assert!(m.tick_at(T0 + H - 10 * M).reminders.is_empty(), "提醒必须去重");
        assert!(m.tick_at(T0 + H - 1 * M).reminders.is_empty(), "提醒只发一次");
        // 开始前 1 秒也不建房
        assert!(m.tick_at(T0 + H - 1).rooms_created.is_empty());

        // 到点：自动建房，主持人自动入会
        let r2 = m.tick_at(T0 + H);
        assert_eq!(r2.rooms_created, vec!["weekly".to_string()]);
        let r = view(&m, "weekly");
        assert_eq!(r.admitted_count, 1);
        assert_eq!(r.max_participants, Some(10));
        assert_eq!(r.ends_at_unix, Some(T0 + H + 30 * M));
        let peers = m.peers_of("weekly").unwrap();
        assert_eq!(peers[0].role, Role::Host);
        assert_eq!(peers[0].display_name, "李四");
        // 幂等：重复 tick 不重复建房
        assert!(m.tick_at(T0 + H + 5 * M).rooms_created.is_empty());
        assert_eq!(m.memory_facts().rooms, 1);
        // 预约里 room_created / reminder_fired 标记已置位
        assert!(m.appt(&a.id).unwrap().room_exists);
        assert!(m.appt(&a.id).unwrap().reminder_fired);

        // 会议结束：自动销毁（与 5 分钟回收规则对齐：会议房不靠宽限期）
        let r3 = m.tick_at(T0 + H + 30 * M);
        assert_eq!(r3.rooms_destroyed, vec!["weekly".to_string()]);
        assert!(m.room_view("weekly").is_err(), "预约结束必须销毁房间");
        assert_eq!(m.memory_facts().rooms, 0);
        // 已结束的预约不会再建房
        assert!(m.tick_at(T0 + 2 * H).rooms_created.is_empty());
    }

    #[test]
    fn tick_reminder_skipped_when_zero_mins() {
        let m = mgr();
        let a = m.create_appt(&appt_req("m1", "h1", T0 + H, 30)).unwrap();
        let mut p = ApptPatch::default();
        p.reminder_mins = Some(0);
        let a = m.update_appt(&a.id, &p).unwrap();
        assert_eq!(a.reminder_mins, 0);
        assert!(m.tick_at(T0 + H - 1 * M).reminders.is_empty(), "reminder_mins=0 表示不提醒");
        // 会议已开始的那一刻不再提醒
        let b = m.create_appt(&appt_req("m2", "h2", T0 + 2 * H, 30)).unwrap();
        assert!(m.tick_at(T0 + 2 * H).reminders.is_empty(), "会议已开始不再提醒");
        assert!(!m.appt(&b.id).unwrap().reminder_fired);
    }

    #[test]
    fn tick_reclaims_empty_appt_room_after_grace() {
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.grace_secs = 300;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.leave("m1", &peer("host")).unwrap();
        // 宽限期未到
        let r1 = m.tick_at(T0 + 100);
        assert!(r1.rooms_reclaimed.is_empty());
        assert!(m.room_view("m1").is_ok());
        // 超过宽限期 → 回收
        let r2 = m.tick_at(T0 + 301);
        assert_eq!(r2.rooms_reclaimed, vec!["m1".to_string()]);
        let f = m.memory_facts();
        assert_eq!(
            f,
            MemoryFacts { rooms: 0, peers: 0, events: 0, appointments: 0 },
            "回收后必须零残留：{f:?}"
        );
        // 幂等：空房不会被重复回收
        assert!(m.tick_at(T0 + 302).rooms_reclaimed.is_empty());
    }

    #[test]
    fn tick_keeps_undestroyed_appt_room_past_grace() {
        // 预约房间在会议进行中：即使超过宽限期也不回收
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.grace_secs = 100;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        m.create_appt(&appt_req("m1", "h1", T0, 60)).unwrap();
        assert!(m.tick_at(T0 + 1).rooms_created.len() == 1);
        assert!(m.room_view("m1").is_ok());
        // 会议进行 30 分钟，远超过 100s 宽限期 —— 因为有主持人在场
        assert!(m.tick_at(T0 + 30 * M).rooms_reclaimed.is_empty());
        assert!(m.room_view("m1").is_ok(), "会议中的房间不能被宽限期回收");
        // 会议结束（60 分钟）→ 到期销毁
        let r = m.tick_at(T0 + 60 * M);
        assert_eq!(r.rooms_destroyed, vec!["m1".to_string()]);
    }

    // ── 查询一致性 / 序列化口径 ─────────────────────────────────────

    #[test]
    fn peers_view_orders_admitted_first() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), password: Some("pw".to_string()), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer_pw("p1", "pw")).unwrap();
        m.join("m1", &peer("p2")).unwrap(); // 等候
        m.join("m1", &peer("p3")).unwrap(); // 等候
        let peers = m.peers_of("m1").unwrap();
        assert_eq!(peers.len(), 4);
        assert_eq!(
            peers.iter().take_while(|p| p.state == PeerState::Admitted).count(),
            2,
            "已入会者应排在前面"
        );
        assert_eq!(m.waitlist_of("m1").unwrap().len(), 2);
        assert!(m.waitlist_of("m1").unwrap().iter().all(|p| p.state == PeerState::Waiting));
        match m.peers_of("ghost") {
            Err(RoomError::NotFound(id)) => assert_eq!(id, "ghost"),
            other => panic!("不存在的房间应报 NotFound，实际 {other:?}"),
        }
        // 房间列表稳定可回放
        m.create_room(&CreateRoom { room_id: "aa".to_string(), host: Some(peer("h2")), ..Default::default() })
            .unwrap();
        let ids: Vec<String> = m.rooms().iter().map(|r| r.id.clone()).collect();
        assert!(ids.windows(2).all(|w| w[0] <= w[1]), "房间列表必须按房间号排序：{ids:?}");
        // 快照不泄漏明文密码
        let v = view(&m, "m1");
        assert!(v.password_set);
        assert!(!serde_json::to_string(&v).unwrap().contains("pw"), "快照不得包含明文密码");
        // 事件日志查询
        let log = m.events_of("m1").unwrap();
        assert!(log.iter().all(|e| e.ts_unix == T0));
        assert!(matches!(m.events_of("ghost"), Err(RoomError::NotFound(_))));
    }

    #[test]
    fn rooms_listing_is_sorted_and_stable() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "z".to_string(), host: Some(peer("h")), ..Default::default() })
            .unwrap();
        m.create_room(&CreateRoom { room_id: "a".to_string(), host: Some(peer("h2")), ..Default::default() })
            .unwrap();
        let ids: Vec<String> = m.rooms().iter().map(|r| r.id.clone()).collect();
        assert_eq!(ids, vec!["a".to_string(), "z".to_string()]);
        // 连续两次结果完全一致（稳定可回放）
        assert_eq!(m.rooms(), m.rooms());
    }

    #[test]
    fn host_without_peer_still_creates_room() {
        // 无 host 的创建（由调度器 / 外部系统创建）也应合法
        let m = mgr();
        let v = m.create_room(&CreateRoom { room_id: "ops".to_string(), password: Some("k".to_string()), max_participants: Some(3), ..Default::default() })
            .unwrap();
        assert_eq!(v.peers.len(), 0);
        assert_eq!(v.peer, "system");
        assert_eq!(kinds(&v), vec![EventKind::Created]);
        assert!(view(&m, "ops").password_set);
        assert_eq!(view(&m, "ops").max_participants, Some(3));
        // 没有主持人 → 任何人都不能执行管控操作
        assert_eq!(m.destroy_room("ops", &peer("anyone")).unwrap_err(), RoomError::Forbidden);
        assert_eq!(m.memory_facts().rooms, 1);
    }

    #[test]
    fn cap_of_resolves_zero_as_unlimited() {
        // Some(0) = 不限制；None = 用配置默认值
        let mut cfg = qm_common::AppConfig::default();
        cfg.room.default_max_participants = 64;
        let m = RoomManager::with_fixed_time(Arc::new(cfg), T0);
        let v = m.create_room(&CreateRoom { room_id: "big".to_string(), max_participants: Some(0), host: Some(peer("h")), ..Default::default() })
            .unwrap();
        assert_eq!(v.room.as_ref().unwrap().max_participants, None, "0 表示不限制");
        for i in 0..70u32 {
            m.join("big", &peer(&format!("p{i}"))).unwrap();
        }
        let v = view(&m, "big");
        assert_eq!(v.admitted_count, 71, "不限制时 64 人默认值不应生效");
        assert!(!v.reclaim_started);
        let v = m.create_room(&CreateRoom { room_id: "dflt".to_string(), host: Some(peer("h2")), ..Default::default() })
            .unwrap();
        assert_eq!(v.room.as_ref().unwrap().max_participants, Some(64), "未指定时用配置默认值");
    }

    #[test]
    fn status_code_mapping_matches_the_doc_table() {
        let cases: [(RoomError, u16); 9] = [
            (RoomError::NotFound("x".to_string()), 404),
            (RoomError::Duplicate("x".to_string()), 409),
            (RoomError::Conflict("x".to_string()), 409),
            (RoomError::Unauthenticated, 403),
            (RoomError::WrongPassword, 403),
            (RoomError::NotInRoom, 403),
            (RoomError::NotParticipant, 403),
            (RoomError::Forbidden, 403),
            (RoomError::Invalid("x".to_string()), 400),
        ];
        for (e, code) in cases {
            assert_eq!(e.status_code(), code, "错误码映射错误：{e}");
            assert!(!e.to_string().is_empty(), "错误必须有人可读描述：{e}");
            assert_eq!(e.to_qm_error().kind(), qm_common::error::ErrorKind::Signaling, "{e}");
        }
    }

    #[test]
    fn status_and_display_are_stable_strings() {
        assert_eq!(Role::Host.to_string(), "host");
        assert_eq!(Role::CoHost.to_string(), "cohost");
        assert_eq!(Role::Participant.to_string(), "participant");
        assert_eq!(PeerState::Admitted.to_string(), "admitted");
        assert_eq!(PeerState::Waiting.to_string(), "waiting");
        assert_eq!(ApptStatus::Scheduled.to_string(), "scheduled");
        assert_eq!(ApptStatus::Cancelled.to_string(), "cancelled");
        let ev = RoomEvent {
            ts_unix: T0,
            seq: 1,
            kind: EventKind::RoleChanged,
            peer_id: "p".to_string(),
            by: "h".to_string(),
            detail: "role=cohost".to_string(),
        };
        let js = serde_json::to_string(&ev).unwrap();
        assert!(js.contains("\"kind\":\"role_changed\""), "事件 kind 必须序列化为小写字符串：{js}");
        // 快照序列化往返完全一致（客户端反序列化口径一致）
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("h")), ..Default::default() })
            .unwrap();
        m.join("m1", &peer("p1")).unwrap();
        let peers = m.peers_of("m1").unwrap();
        let back: Vec<PeerView> = serde_json::from_str(&serde_json::to_string(&peers).unwrap()).unwrap();
        assert_eq!(back, peers, "快照序列化往返必须完全一致");
    }

    #[test]
    fn intranet_peer_check_rejects_public_and_bad_addresses() {
        let cfg = qm_common::AppConfig::default();
        assert!(ensure_intranet_peer(&cfg, "192.168.0.42:5060").is_ok(), "内网地址应放行");
        assert!(ensure_intranet_peer(&cfg, "8.8.8.8:5060").is_err(), "公网地址必须拒绝");
        assert!(ensure_intranet_peer(&cfg, "10.1.2.3:5060").is_err(), "未声明的内网段也拒绝");
        assert!(ensure_intranet_peer(&cfg, "not-an-ip").is_err(), "非法地址必须拒绝");
    }

    #[test]
    fn peer_ref_defaults_and_empty_ids_get_uuid() {
        let a = peer_ref_to_peer(&peer("h")).unwrap();
        assert_eq!(a.id, "h");
        assert_eq!(a.role, Role::Participant);
        assert_eq!(a.mic_effective(), false);
        // 空 id 自动分配 uuid，且两次分配不同
        let empty = PeerRef { address: "192.168.0.1:1".to_string(), ..Default::default() };
        let (x, y) = (peer_id_of(&empty), peer_id_of(&empty));
        assert!(x.len() > 8 && x != y, "空 peer_id 必须分配唯一 uuid：{x} / {y}");
        // display_name 回退到 peer id
        assert_eq!(display_name_of(&peer("p9")), "p9");
        let named = PeerRef { id: "p9".to_string(), display_name: Some("  ".to_string()), ..Default::default() };
        assert_eq!(display_name_of(&named), "p9", "空白昵称回退到 id");
    }






    #[test]
    fn clock_fixed_is_deterministic() {
        let m = mgr();
        m.create_room(&CreateRoom { room_id: "m1".to_string(), host: Some(peer("host")), ..Default::default() })
            .unwrap();
        assert_eq!(view(&m, "m1").created_at_unix, T0, "固定时钟必须可断言");
        m.set_fixed_time(T0 + 1000);
        m.join("m1", &peer("late")).unwrap();
        assert_eq!(view(&m, "m1").last_activity_unix, T0 + 1000);
    }
