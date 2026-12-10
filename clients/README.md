# QuickMeet 全平台客户端矩阵

| 端 | 路径 | 技术栈 | 说明 |
| :--- | :--- | :--- | :--- |
| **Web 会议室 & SDK** | `web/room/index.html`、`web/sdk/quickmeet-sdk.js` | 原生 ES Module + WebRTC | 零构建，支持屏幕共享、Simulcast、E2EE、QuickRelay 与自动 ICE Restart |
| **桌面端 (Win/macOS/Linux)** | `clients/desktop-tauri/` | Tauri v2 + Rust | 直接打包 `web/room/` 为原生桌面应用 |
| **跨平台移动端 (iOS/Android)** | `clients/mobile-flutter/` | Flutter + `flutter_webrtc` | 复用 `mobile/quickmeet_mobile_sdk.dart` |
| **原生 Android SDK** | `clients/android-kotlin/QuickMeetAndroidClient.kt` | Kotlin | 对接 `org.webrtc.PeerConnection` + QuickRelay |
| **原生 iOS SDK** | `clients/ios-swift/QuickMeetIOSClient.swift` | Swift | 对接 `WebRTC.framework` + QuickRelay |
| **Rust 原生 CLI** | `demos/qm-demo/` | Rust + `webrtc-rs` | 命令行测试、信令、集群与 QuickRelay 联调 |
