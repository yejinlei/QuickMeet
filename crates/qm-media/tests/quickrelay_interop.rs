#![cfg(feature = "webrtc")]

use std::time::Duration;

use qm_media::peer_connection::{
    exchange_candidates_until_connected, negotiate, new_pair_with_config,
    rtc_configuration_with_ice, StreamConfig,
};
use webrtc::ice_transport::ice_server::RTCIceServer;

#[tokio::test]
async fn quickmeet_webrtc_pair_with_quickrelay_stun() {
    let stun_url = std::env::var("QM_TEST_STUN_URL")
        .unwrap_or_else(|_| "stun:127.0.0.1:13478".to_string());
    let ice_servers = vec![RTCIceServer {
        urls: vec![stun_url.clone()],
        ..Default::default()
    }];
    let cfg = rtc_configuration_with_ice(ice_servers, false);
    assert_eq!(cfg.ice_servers.len(), 1);
    assert_eq!(cfg.ice_servers[0].urls[0], stun_url);

    let streams = vec![StreamConfig::audio(vec![0xF8, 0xFF, 0xFE])];
    let pair = new_pair_with_config(&streams, cfg)
        .await
        .expect("create PeerConnection pair with QuickRelay STUN");
    negotiate(&pair).await.expect("SDP negotiate");
    exchange_candidates_until_connected(&pair, Duration::from_secs(10))
        .await
        .expect("ICE + DTLS connect via QuickRelay STUN");
    assert!(pair.both_connected());
    let _ = pair.pc1.close().await;
    let _ = pair.pc2.close().await;
    println!(
        "[INTEROP] QuickMeet webrtc-rs PeerConnection pair connected with QuickRelay STUN ({stun_url})"
    );
}
