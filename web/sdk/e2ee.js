/**
 * QuickMeet Browser E2EE (End-to-End Media Frame Encryption)
 *
 * Uses Web Crypto API (AES-GCM 256-bit derived via SHA-256 from room passphrase)
 * + WebRTC Encoded Transform (`createEncodedStreams()`) to encrypt/decrypt
 * media frame payloads in the browser while leaving the unencrypted header
 * intact for SFU selective forwarding (zero server decryption).
 */
export class QuickMeetE2EE {
  constructor() {
    this.key = null;
    this.enabled = false;
    this.frameCounter = 0;
  }

  async setPassphrase(passphrase) {
    if (!passphrase || !crypto || !crypto.subtle) {
      this.key = null;
      this.enabled = false;
      return false;
    }
    const raw = new TextEncoder().encode(passphrase);
    const hash = await crypto.subtle.digest('SHA-256', raw);
    this.key = await crypto.subtle.importKey('raw', hash, { name: 'AES-GCM' }, false, ['encrypt', 'decrypt']);
    this.enabled = true;
    return true;
  }

  disable() {
    this.key = null;
    this.enabled = false;
  }

  /** Attach real AES-GCM frame encryption transform to an RTCRtpSender. */
  attachSender(sender) {
    if (!sender || typeof sender.createEncodedStreams !== 'function') return false;
    if (sender.__qmE2eeAttached) return true;
    sender.__qmE2eeAttached = true;
    const { readable, writable } = sender.createEncodedStreams();
    const self = this;
    const transform = new TransformStream({
      async transform(frame, controller) {
        if (!self.enabled || !self.key || !frame.data || frame.data.byteLength <= 10) {
          controller.enqueue(frame);
          return;
        }
        try {
          const iv = new Uint8Array(12);
          const view = new DataView(iv.buffer);
          view.setUint32(0, ++self.frameCounter);
          view.setUint32(4, frame.timestamp || 0);
          // Keep first 10 bytes unencrypted so SFU/VP8/Opus packetizer can inspect frame header
          const headerLen = 10;
          const plain = new Uint8Array(frame.data, headerLen);
          const cipher = new Uint8Array(await crypto.subtle.encrypt({ name: 'AES-GCM', iv }, self.key, plain));
          const out = new Uint8Array(headerLen + 12 + cipher.byteLength);
          out.set(new Uint8Array(frame.data, 0, headerLen), 0);
          out.set(iv, headerLen);
          out.set(cipher, headerLen + 12);
          frame.data = out.buffer;
        } catch (_) {}
        controller.enqueue(frame);
      },
    });
    readable.pipeThrough(transform).pipeTo(writable).catch(() => {});
    return true;
  }

  /** Attach real AES-GCM frame decryption transform to an RTCRtpReceiver. */
  attachReceiver(receiver) {
    if (!receiver || typeof receiver.createEncodedStreams !== 'function') return false;
    if (receiver.__qmE2eeAttached) return true;
    receiver.__qmE2eeAttached = true;
    const { readable, writable } = receiver.createEncodedStreams();
    const self = this;
    const transform = new TransformStream({
      async transform(frame, controller) {
        if (!self.enabled || !self.key || !frame.data || frame.data.byteLength <= 22) {
          controller.enqueue(frame);
          return;
        }
        try {
          const headerLen = 10;
          const iv = new Uint8Array(frame.data, headerLen, 12);
          const cipher = new Uint8Array(frame.data, headerLen + 12);
          const plain = new Uint8Array(await crypto.subtle.decrypt({ name: 'AES-GCM', iv }, self.key, cipher));
          const out = new Uint8Array(headerLen + plain.byteLength);
          out.set(new Uint8Array(frame.data, 0, headerLen), 0);
          out.set(plain, headerLen);
          frame.data = out.buffer;
        } catch (_) {}
        controller.enqueue(frame);
      },
    });
    readable.pipeThrough(transform).pipeTo(writable).catch(() => {});
    return true;
  }
}
