import 'package:flutter/material.dart';
import '../../mobile/quickmeet_mobile_sdk.dart';

void main() => runApp(const QuickMeetApp());

class QuickMeetApp extends StatelessWidget {
  const QuickMeetApp({super.key});

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'QuickMeet Mobile',
      theme: ThemeData.dark(useMaterial3: true),
      home: const MeetingLobbyPage(),
    );
  }
}

class MeetingLobbyPage extends StatefulWidget {
  const MeetingLobbyPage({super.key});
  @override
  State<MeetingLobbyPage> createState() => _MeetingLobbyPageState();
}

class _MeetingLobbyPageState extends State<MeetingLobbyPage> {
  final _roomCtrl = TextEditingController(text: 'demo-room');
  final _stunCtrl = TextEditingController(text: 'stun:192.168.0.10:3478');
  String _status = 'Ready';

  void _join() {
    final client = QuickMeetMobileClient(
      signalingUrl: 'ws://192.168.0.10:8081/ws',
      roomId: _roomCtrl.text.trim(),
      userId: 'mobile-${DateTime.now().millisecondsSinceEpoch % 1000}',
      iceServers: [QuickRelayIceServer(urls: [_stunCtrl.text.trim()])],
    );
    final cfg = client.buildRtcConfiguration();
    setState(() => _status = 'RTCConfiguration ready: ${cfg['iceServers']}');
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('QuickMeet Mobile (iOS/Android)')),
      body: Padding(
        padding: const EdgeInsets.all(20),
        child: Column(
          children: [
            TextField(controller: _roomCtrl, decoration: const InputDecoration(labelText: '房间号')),
            TextField(controller: _stunCtrl, decoration: const InputDecoration(labelText: 'QuickRelay STUN/TURN')),
            const SizedBox(height: 16),
            ElevatedButton(onPressed: _join, child: const Text('加入会议')),
            const SizedBox(height: 16),
            Text(_status),
          ],
        ),
      ),
    );
  }
}
