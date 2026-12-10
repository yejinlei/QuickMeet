package io.quickmeet.android

import org.json.JSONObject

/**
 * QuickMeet Native Android Demo Client (Kotlin)
 * Complete signaling + ICE Restart + QuickRelay STUN/TURN configuration helper.
 * Drop into an Android project with `io.getstream:stream-webrtc-android` + `okhttp3`.
 */
data class QuickRelayServer(
    val urls: List<String>,
    val username: String = "",
    val credential: String = ""
)

interface SignalingTransport {
    fun sendText(json: String)
}

class QuickMeetAndroidClient(
    val signalingUrl: String,
    val roomId: String,
    val userId: String,
    val iceServers: List<QuickRelayServer> = emptyList(),
    val forceRelay: Boolean = false
) {
    private var iceRestartAttempts = 0

    fun buildJoinMessage(): String = JSONObject()
        .put("action", "join")
        .put("room", roomId)
        .put("user", userId)
        .toString()

    fun buildOfferMessage(sdp: String): String = JSONObject()
        .put("action", "offer")
        .put("room", roomId)
        .put("sdp", sdp)
        .toString()

    fun buildCandidateMessage(sdpMid: String, sdpMLineIndex: Int, candidate: String): String =
        JSONObject()
            .put("action", "candidate")
            .put("room", roomId)
            .put(
                "candidate",
                JSONObject()
                    .put("sdpMid", sdpMid)
                    .put("sdpMLineIndex", sdpMLineIndex)
                    .put("candidate", candidate)
            )
            .toString()

    fun shouldAttemptIceRestart(state: String): Boolean {
        if ((state == "FAILED" || state == "DISCONNECTED") && iceRestartAttempts < 3) {
            iceRestartAttempts++
            return true
        }
        if (state == "CONNECTED" || state == "COMPLETED") {
            iceRestartAttempts = 0
        }
        return false
    }

    fun startSession(transport: SignalingTransport, localOfferSdp: String) {
        transport.sendText(buildJoinMessage())
        transport.sendText(buildOfferMessage(localOfferSdp))
    }
}
