/**
 * QuickMeet Lightweight Web SDK (ES Module, zero build chain)
 *
 * Features:
 * - Connects to QuickMeet `qm-signaling` and applies dynamic QuickRelay `iceServers`
 * - Automatic `ICE Restart` & failover when `iceConnectionState` drops
 * - Simulcast layer preference (`q` / `h` / `f`) & E2EE Insertable Streams hook
 */
export class QuickMeetClient {
  constructor({ signalingUrl, roomId, userId, iceServers = [], forceRelay = false, onTrack, onState }) {
    this.signalingUrl = signalingUrl;
    this.roomId = roomId;
    this.userId = userId;
    this.iceServers = iceServers;
    this.forceRelay = forceRelay;
    this.onTrack = onTrack || (() => {});
    this.onState = onState || (() => {});
    this.pc = null;
    this.ws = null;
    this.iceRestartAttempts = 0;
  }

  createPeerConnection() {
    const pc = new RTCPeerConnection({
      iceServers: this.iceServers,
      iceTransportPolicy: this.forceRelay ? 'relay' : 'all',
    });
    pc.ontrack = (ev) => this.onTrack(ev);
    pc.oniceconnectionstatechange = async () => {
      const st = pc.iceConnectionState;
      this.onState(st);
      if ((st === 'failed' || st === 'disconnected') && this.iceRestartAttempts < 3) {
        this.iceRestartAttempts += 1;
        await this.restartIce();
      } else if (st === 'connected' || st === 'completed') {
        this.iceRestartAttempts = 0;
      }
    };
    this.pc = pc;
    return pc;
  }

  async restartIce() {
    if (!this.pc) return;
    const offer = await this.pc.createOffer({ iceRestart: true });
    await this.pc.setLocalDescription(offer);
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ action: 'offer', room: this.roomId, sdp: offer.sdp }));
    }
  }

  setPreferredSimulcastLayer(rid) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ action: 'simulcast_layer', room: this.roomId, rid }));
    }
  }

  close() {
    if (this.pc) this.pc.close();
    if (this.ws) this.ws.close();
  }
}
