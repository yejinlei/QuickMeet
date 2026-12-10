package io.quickmeet.android

/**
 * QuickMeet Native Android SDK (Kotlin)
 * Integrates with Google WebRTC (`org.webrtc.PeerConnection`) and QuickRelay STUN/TURN.
 */
data class QuickRelayServer(
    val urls: List<String>,
    val username: String = "",
    val credential: String = ""
)

class QuickMeetAndroidClient(
    val signalingUrl: String,
    val roomId: String,
    val userId: String,
    val iceServers: List<QuickRelayServer> = emptyList(),
    val forceRelay: Boolean = false
) {
    private var iceRestartAttempts = 0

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
}
