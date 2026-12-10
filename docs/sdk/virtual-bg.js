/**
 * QuickMeet Offline Client-Side Virtual Background Pipeline (0 Server CPU)
 *
 * Supports true two-layer foreground/background compositing:
 * - Modes: 'none' | 'blur' (background-only blur) | 'image' (custom bg) | 'color'
 * - Pluggable offline ML segmenter: pass `segmenter: async (video) => maskCanvasOrBitmap`
 *   (e.g. local MediaPipe SelfieSegmentation or ONNX Runtime Web MODNet/SINet).
 * - Built-in zero-dependency soft portrait mask fallback when no ML model is loaded.
 */
export class VirtualBackgroundProcessor {
  constructor(
    sourceVideo,
    { mode = 'blur', width = 640, height = 360, fps = 30, bgImage = null, bgColor = '#0f172a', segmenter = null } = {}
  ) {
    this.video = sourceVideo;
    this.mode = mode;
    this.bgImage = bgImage;
    this.bgColor = bgColor;
    this.segmenter = segmenter;
    this.fps = fps;
    this.rafId = null;

    this.outCanvas = document.createElement('canvas');
    this.outCanvas.width = width;
    this.outCanvas.height = height;
    this.outCtx = this.outCanvas.getContext('2d');

    this.fgCanvas = document.createElement('canvas');
    this.fgCanvas.width = width;
    this.fgCanvas.height = height;
    this.fgCtx = this.fgCanvas.getContext('2d');

    this.maskCanvas = document.createElement('canvas');
    this.maskCanvas.width = width;
    this.maskCanvas.height = height;
    this.maskCtx = this.maskCanvas.getContext('2d');
  }

  setMode(mode) { this.mode = mode; }
  setBackgroundImage(img) { this.bgImage = img; this.mode = 'image'; }
  setSegmenter(fn) { this.segmenter = fn; }

  /** Draw a soft feathered portrait fallback mask when no local ML model is attached. */
  _drawFallbackMask() {
    const { width: w, height: h } = this.maskCanvas;
    const ctx = this.maskCtx;
    ctx.clearRect(0, 0, w, h);
    const grad = ctx.createRadialGradient(w * 0.5, h * 0.48, w * 0.14, w * 0.5, h * 0.52, w * 0.36);
    grad.addColorStop(0, 'rgba(255,255,255,1)');
    grad.addColorStop(0.75, 'rgba(255,255,255,0.95)');
    grad.addColorStop(1, 'rgba(255,255,255,0)');
    ctx.fillStyle = grad;
    ctx.fillRect(0, 0, w, h);
    return this.maskCanvas;
  }

  async _renderFrame() {
    const { width: w, height: h } = this.outCanvas;
    const ctx = this.outCtx;
    if (this.mode === 'none') {
      ctx.drawImage(this.video, 0, 0, w, h);
      return;
    }

    // 1. Obtain foreground alpha mask (pluggable local ML model or soft portrait fallback)
    const mask = this.segmenter ? await this.segmenter(this.video) : this._drawFallbackMask();

    // 2. Cut out sharp foreground person using destination-in
    const fg = this.fgCtx;
    fg.globalCompositeOperation = 'source-over';
    fg.clearRect(0, 0, w, h);
    fg.drawImage(this.video, 0, 0, w, h);
    fg.globalCompositeOperation = 'destination-in';
    fg.drawImage(mask, 0, 0, w, h);

    // 3. Draw background layer (blurred video, custom image, or solid color)
    ctx.save();
    ctx.globalCompositeOperation = 'source-over';
    if (this.mode === 'blur') {
      ctx.filter = 'blur(12px)';
      ctx.drawImage(this.video, 0, 0, w, h);
      ctx.filter = 'none';
    } else if (this.mode === 'image' && this.bgImage) {
      ctx.drawImage(this.bgImage, 0, 0, w, h);
    } else {
      ctx.fillStyle = this.bgColor;
      ctx.fillRect(0, 0, w, h);
    }

    // 4. Composite sharp foreground person on top
    ctx.drawImage(this.fgCanvas, 0, 0, w, h);
    ctx.restore();
  }

  start() {
    let busy = false;
    const loop = () => {
      if (!busy) {
        busy = true;
        this._renderFrame().finally(() => { busy = false; });
      }
      this.rafId = requestAnimationFrame(loop);
    };
    loop();
    return this.outCanvas.captureStream(this.fps);
  }

  stop() {
    if (this.rafId) cancelAnimationFrame(this.rafId);
    this.rafId = null;
  }
}
