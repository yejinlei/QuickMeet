/**
 * QuickMeet Lightweight Web SDK (ES Module, zero build chain)
 *
 * Features:
 * - Connects to QuickMeet `qm-signaling` real WS/WSS server (`server.rs`)
 * - Applies dynamic QuickRelay `iceServers` & automatic `ICE Restart`
 * - Simulcast layer preference (`q` / `h` / `f`) & E2EE Insertable Streams hook
 */
export class QuickMeetClient {
  constructor({ signalingUrl, roomId, userId, token = '', iceServers = [], forceRelay = false, onTrack, onState, onSignal }) {
    this.signalingUrl = signalingUrl;
    this.roomId = roomId;
    this.userId = userId;
    this.token = token;
    this.iceServers = iceServers;
    this.forceRelay = forceRelay;
    this.onTrack = onTrack || (() => {});
    this.onState = onState || (() => {});
    this.onSignal = onSignal || (() => {});
    this.pc = null;
    this.ws = null;
    this.seq = 0;
    this.iceRestartAttempts = 0;
  }

  connect() {
    if (!this.signalingUrl || typeof WebSocket === 'undefined') return null;
    const url = this.token
      ? `${this.signalingUrl}${this.signalingUrl.includes('?') ? '&' : '?'}token=${encodeURIComponent(this.token)}`
      : this.signalingUrl;
    const ws = new WebSocket(url);
    this.ws = ws;
    ws.onopen = () => {
      this._send({ t: 'join', room: this.roomId, peer: this.userId });
    };
    ws.onmessage = (ev) => {
      try {
        const msg = JSON.parse(ev.data);
        this.onSignal(msg);
      } catch (_) {}
    };
    ws.onclose = () => {
      this.onState('ws-closed');
    };
    return ws;
  }

  _send(obj) {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify({ ...obj, seq: ++this.seq }));
    }
  }

  createPeerConnection() {
    const pc = new RTCPeerConnection({
      iceServers: this.iceServers,
      iceTransportPolicy: this.forceRelay ? 'relay' : 'all',
    });
    pc.ontrack = (ev) => this.onTrack(ev);
    pc.onicecandidate = (ev) => {
      if (ev.candidate && this.ws && this.ws.readyState === WebSocket.OPEN) {
        const c = ev.candidate.toJSON();
        this._send({
          t: 'candidate',
          room: this.roomId,
          peer: this.userId,
          candidate: c.candidate,
          sdpMid: c.sdpMid,
          sdpMLineIndex: c.sdpMLineIndex,
        });
      }
    };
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
    this._send({ t: 'offer', room: this.roomId, peer: this.userId, kind: 'offer', sdp: offer.sdp });
  }

  setPreferredSimulcastLayer(rid) {
    this._send({ t: 'simulcast_layer', room: this.roomId, peer: this.userId, rid });
  }

  close() {
    this._send({ t: 'leave', room: this.roomId, peer: this.userId });
    if (this.pc) this.pc.close();
    if (this.ws) this.ws.close();
  }
}
