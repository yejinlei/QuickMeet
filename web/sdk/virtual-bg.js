/**
 * QuickMeet Offline Client-Side Virtual Background Filter (0 Server CPU)
 * Supports: 'none' | 'blur' | 'tint' — outputs a standard MediaStreamTrack.
 */
export class VirtualBackgroundProcessor {
  constructor(sourceVideo, { mode = 'blur', width = 640, height = 360, fps = 30 } = {}) {
    this.video = sourceVideo;
    this.mode = mode;
    this.canvas = document.createElement('canvas');
    this.canvas.width = width;
    this.canvas.height = height;
    this.ctx = this.canvas.getContext('2d');
    this.fps = fps;
    this.rafId = null;
  }

  setMode(mode) {
    this.mode = mode;
  }

  start() {
    const render = () => {
      const { width, height } = this.canvas;
      this.ctx.save();
      this.ctx.filter = this.mode === 'blur' ? 'blur(8px)' : 'none';
      this.ctx.drawImage(this.video, 0, 0, width, height);
      if (this.mode === 'tint') {
        this.ctx.fillStyle = 'rgba(15, 23, 42, 0.35)';
        this.ctx.fillRect(0, 0, width, height);
      }
      this.ctx.restore();
      this.rafId = requestAnimationFrame(render);
    };
    render();
    return this.canvas.captureStream(this.fps);
  }

  stop() {
    if (this.rafId) cancelAnimationFrame(this.rafId);
    this.rafId = null;
  }
}
