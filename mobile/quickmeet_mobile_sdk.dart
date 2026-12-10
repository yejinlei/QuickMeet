/// QuickMeet Cross-Platform Mobile SDK (Flutter / Dart)
/// Speaks the same WSS signaling protocol as `web/sdk/quickmeet-sdk.js`
/// and integrates dynamic QuickRelay `iceServers` + automatic ICE Restart.

class QuickRelayIceServer {
  final List<String> urls;
  final String? username;
  final String? credential;

  const QuickRelayIceServer({required this.urls, this.username, this.credential});

  Map<String, dynamic> toRtcMap() => {
        'urls': urls,
        if (username != null) 'username': username,
        if (credential != null) 'credential': credential,
      };
}

class QuickMeetMobileClient {
  final String signalingUrl;
  final String roomId;
  final String userId;
  final List<QuickRelayIceServer> iceServers;
  final bool forceRelay;
  int _iceRestartCount = 0;

  QuickMeetMobileClient({
    required this.signalingUrl,
    required this.roomId,
    required this.userId,
    this.iceServers = const [],
    this.forceRelay = false,
  });

  Map<String, dynamic> buildRtcConfiguration() => {
        'iceServers': iceServers.map((s) => s.toRtcMap()).toList(),
        'iceTransportPolicy': forceRelay ? 'relay' : 'all',
      };

  bool shouldAttemptIceRestart(String iceConnectionState) {
    if ((iceConnectionState == 'failed' || iceConnectionState == 'disconnected') &&
        _iceRestartCount < 3) {
      _iceRestartCount++;
      return true;
    }
    if (iceConnectionState == 'connected' || iceConnectionState == 'completed') {
      _iceRestartCount = 0;
    }
    return false;
  }
}
