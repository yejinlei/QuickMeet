/**
 * QuickMeet Real-Time CV Bounding-Box Overlay Renderer
 * Renders `VisionFrameResult` JSON received over WebRTC DataChannel onto an
 * HTML5 Canvas positioned over a `<video>` element (zero server video re-encoding).
 */
export class CvOverlayRenderer {
  constructor(canvas) {
    this.canvas = canvas;
    this.ctx = canvas.getContext('2d');
  }

  render(result) {
    const { width: w, height: h } = this.canvas;
    const ctx = this.ctx;
    ctx.clearRect(0, 0, w, h);
    if (!result || !Array.isArray(result.boxes)) return;

    for (const b of result.boxes) {
      const rx = b.x * w, ry = b.y * h, rw = b.w * w, rh = b.h * h;
      const color = b.alert ? '#ef4444' : '#34d399';
      ctx.strokeStyle = color;
      ctx.lineWidth = 2.5;
      ctx.strokeRect(rx, ry, rw, rh);

      const text = `${b.label} ${Math.round((b.conf || 0) * 100)}%`;
      ctx.font = 'bold 13px system-ui, sans-serif';
      const tw = ctx.measureText(text).width + 10;
      ctx.fillStyle = color;
      ctx.fillRect(rx, Math.max(0, ry - 20), tw, 20);
      ctx.fillStyle = b.alert ? '#ffffff' : '#04201a';
      ctx.fillText(text, rx + 5, Math.max(14, ry - 5));
    }
  }

  clear() {
    this.ctx.clearRect(0, 0, this.canvas.width, this.canvas.height);
  }
}
