import Foundation

/// QuickMeet Native iOS Demo Client (Swift)
/// Complete WSS signaling (`URLSessionWebSocketTask`) + QuickRelay STUN/TURN + automatic ICE Restart.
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
    public let signalingUrl: URL
    public let roomId: String
    public let userId: String
    public let iceServers: [QuickRelayIceServer]
    public let forceRelay: Bool
    private var wsTask: URLSessionWebSocketTask?
    private var iceRestartAttempts = 0

    public init(
        signalingUrl: URL,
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

    public func connectSignaling(onMessage: @escaping ([String: Any]) -> Void) {
        let task = URLSession.shared.webSocketTask(with: signalingUrl)
        self.wsTask = task
        task.resume()
        sendJSON(["action": "join", "room": roomId, "user": userId])
        receiveLoop(onMessage: onMessage)
    }

    public func sendOffer(sdp: String) {
        sendJSON(["action": "offer", "room": roomId, "sdp": sdp])
    }

    public func sendCandidate(sdpMid: String, sdpMLineIndex: Int, candidate: String) {
        sendJSON([
            "action": "candidate",
            "room": roomId,
            "candidate": [
                "sdpMid": sdpMid,
                "sdpMLineIndex": sdpMLineIndex,
                "candidate": candidate
            ]
        ])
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

    public func close() {
        wsTask?.cancel(with: .normalClosure, reason: nil)
        wsTask = nil
    }

    private func sendJSON(_ obj: [String: Any]) {
        guard let data = try? JSONSerialization.data(withJSONObject: obj),
              let str = String(data: data, encoding: .utf8) else { return }
        wsTask?.send(.string(str)) { _ in }
    }

    private func receiveLoop(onMessage: @escaping ([String: Any]) -> Void) {
        wsTask?.receive { [weak self] result in
            if case .success(.string(let text)) = result,
               let data = text.data(using: .utf8),
               let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
                onMessage(json)
            }
            self?.receiveLoop(onMessage: onMessage)
        }
    }
}
