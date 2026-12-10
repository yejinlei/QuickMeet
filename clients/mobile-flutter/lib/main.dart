import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:web_socket_channel/web_socket_channel.dart';
import '../../mobile/quickmeet_mobile_sdk.dart';

void main() => runApp(const QuickMeetApp());

class QuickMeetApp extends StatelessWidget {
  const QuickMeetApp({super.key});
  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'QuickMeet Mobile Demo',
      theme: ThemeData.dark(useMaterial3: true),
      home: const MeetingRoomPage(),
    );
  }
}

class MeetingRoomPage extends StatefulWidget {
  const MeetingRoomPage({super.key});
  @override
  State<MeetingRoomPage> createState() => _MeetingRoomPageState();
}

class _MeetingRoomPageState extends State<MeetingRoomPage> {
  final _roomCtrl = TextEditingController(text: 'demo-room');
  final _sigCtrl = TextEditingController(text: 'ws://192.168.0.10:8081/ws');
  final _stunCtrl = TextEditingController(text: 'stun:192.168.0.10:3478');
  final _localRenderer = RTCVideoRenderer();
  final _remoteRenderer = RTCVideoRenderer();
  RTCPeerConnection? _pc;
  WebSocketChannel? _ws;
  MediaStream? _localStream;
  QuickMeetMobileClient? _client;
  String _iceState = 'idle';

  @override
  void initState() {
    super.initState();
    _localRenderer.initialize();
    _remoteRenderer.initialize();
  }

  Future<void> _join() async {
    await _leave();
    _client = QuickMeetMobileClient(
      signalingUrl: _sigCtrl.text.trim(),
      roomId: _roomCtrl.text.trim(),
      userId: 'flutter-${DateTime.now().millisecondsSinceEpoch % 10000}',
      iceServers: [QuickRelayIceServer(urls: [_stunCtrl.text.trim()])],
    );
    _localStream = await navigator.mediaDevices.getUserMedia({'video': true, 'audio': true});
    _localRenderer.srcObject = _localStream;

    _pc = await createPeerConnection(_client!.buildRtcConfiguration());
    _localStream!.getTracks().forEach((t) => _pc!.addTrack(t, _localStream!));
    _pc!.onTrack = (ev) {
      if (ev.streams.isNotEmpty) setState(() => _remoteRenderer.srcObject = ev.streams.first);
    };
    _pc!.onIceConnectionState = (st) async {
      setState(() => _iceState = st.name);
      if (_client!.shouldAttemptIceRestart(st.name)) {
        final offer = await _pc!.createOffer({'iceRestart': true});
        await _pc!.setLocalDescription(offer);
        _ws?.sink.add(jsonEncode({'action': 'offer', 'room': _client!.roomId, 'sdp': offer.sdp}));
      }
    };

    _ws = WebSocketChannel.connect(Uri.parse(_client!.signalingUrl));
    _ws!.stream.listen((msg) async {
      final data = jsonDecode(msg as String) as Map<String, dynamic>;
      if (data['action'] == 'answer' && data['sdp'] != null) {
        await _pc!.setRemoteDescription(RTCSessionDescription(data['sdp'] as String, 'answer'));
      } else if (data['action'] == 'candidate' && data['candidate'] != null) {
        final c = data['candidate'] as Map<String, dynamic>;
        await _pc!.addCandidate(RTCIceCandidate(c['candidate'], c['sdpMid'], c['sdpMLineIndex']));
      }
    });

    final offer = await _pc!.createOffer();
    await _pc!.setLocalDescription(offer);
    _ws!.sink.add(jsonEncode({'action': 'join', 'room': _client!.roomId, 'user': _client!.userId}));
    _ws!.sink.add(jsonEncode({'action': 'offer', 'room': _client!.roomId, 'sdp': offer.sdp}));
  }

  Future<void> _leave() async {
    await _pc?.close();
    await _ws?.sink.close();
    _localStream?.getTracks().forEach((t) => t.stop());
    _pc = null;
    _ws = null;
    setState(() => _iceState = 'closed');
  }

  @override
  void dispose() {
    _leave();
    _localRenderer.dispose();
    _remoteRenderer.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: Text('QuickMeet Flutter · ICE: $_iceState')),
      body: Column(
        children: [
          Expanded(
            child: Row(
              children: [
                Expanded(child: RTCVideoView(_localRenderer, mirror: true)),
                Expanded(child: RTCVideoView(_remoteRenderer)),
              ],
            ),
          ),
          Padding(
            padding: const EdgeInsets.all(12),
            child: Column(
              children: [
                TextField(controller: _roomCtrl, decoration: const InputDecoration(labelText: '房间号')),
                TextField(controller: _stunCtrl, decoration: const InputDecoration(labelText: 'QuickRelay STUN/TURN')),
                const SizedBox(height: 8),
                Row(
                  mainAxisAlignment: MainAxisAlignment.center,
                  children: [
                    ElevatedButton(onPressed: _join, child: const Text('加入会议')),
                    const SizedBox(width: 12),
                    ElevatedButton(onPressed: _leave, child: const Text('离开')),
                  ],
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
