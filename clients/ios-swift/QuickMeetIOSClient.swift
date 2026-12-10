import Foundation

/// QuickMeet Native iOS SDK (Swift)
/// Integrates with WebRTC.framework (`RTCPeerConnection`) and QuickRelay STUN/TURN.
public struct QuickRelayIceServer {
    public let urls: [String]
    public let username: String?
    public let credential: String?

    public init(urls: [String], username: String? = nil, credential: String? = nil) {
        self.urls = urls
        self.username = username
        self.credential = credential
    }
}

public final class QuickMeetIOSClient {
    public let signalingUrl: String
    public let roomId: String
    public let userId: String
    public let iceServers: [QuickRelayIceServer]
    public let forceRelay: Bool
    private var iceRestartAttempts = 0

    public init(
        signalingUrl: String,
        roomId: String,
        userId: String,
        iceServers: [QuickRelayIceServer] = [],
        forceRelay: Bool = false
    ) {
        self.signalingUrl = signalingUrl
        self.roomId = roomId
        self.userId = userId
        self.iceServers = iceServers
        self.forceRelay = forceRelay
    }

    public func shouldAttemptIceRestart(state: String) -> Bool {
        if (state == "failed" || state == "disconnected") && iceRestartAttempts < 3 {
            iceRestartAttempts += 1
            return true
        }
        if state == "connected" || state == "completed" {
            iceRestartAttempts = 0
        }
        return false
    }
}
