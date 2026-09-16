#!/usr/bin/env python3
"""生成浏览器互通用的**真实**编解码码流资产。

为什么需要这个脚本
------------------
`qm-demo --interop` 的 SFU 侧走 webrtc-rs 0.17.1 的真实 packetizer
（`rtp::codecs::vp8::Vp8Payloader` / `H264Payloader` / `OpusPayloader`）+
DTLS/SRTP。packetizer 只负责把**已经编好码**的载荷打成 RTP 包；它不会
编码。如果喂的是确定性合成帧（YUV 平面 + RLE），浏览器收到的字节虽然
能正确重组成 RTP 帧（`framesReceived > 0`），但解不出画面
（`framesDecoded == 0`）——那不算"真实 VP8/H.264/Opus 互通"。

本脚本用 ffmpeg（libvpx / libx264 / libopus）产出一份**真码流**，按帧
切成 `[len:4LE][payload]` 的裸列表落到 `demos/qm-demo/assets/`：

    vp8.bin    每帧一个 libvpx VP8 关键帧（IVF 解包）
    h264.bin   每帧一个 SPS+PPS+IDR 组（Annex B，x264）
    opus.bin   每个 20ms 包一个 Opus 载荷（OGG 解包，跳过 OpusHead/注释页）

关键帧每帧一张（VP8 `-g 1`、x264 `keyint=1`），因为 demo 会把这份
资产循环回喂——任何一帧都能独立解码，不存在缺参考帧的解码失败。

前置条件：ffmpeg 8.x（自带 libvpx / libx264 / libopus）。
生成物已提交进仓库，CI 不需要 ffmpeg。

用法：
    python tools/gen_media_assets.py
"""

from __future__ import annotations

import os
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT_DIR = os.path.join(ROOT, "crates", "qm-media", "assets")

WIDTH = 640
HEIGHT = 360
FPS = 15
FRAMES = 30

# VP8 / H.264 码率：只够让"真实解码"成立，同时把二进制体量压在几百 KB 内
# （`include_bytes!` 直接进 demo 可执行文件）。
VP8_BITRATE = "150k"
H264_BITRATE = "250k"
OPUS_BITRATE = "32k"


def say(msg: str) -> None:
    print(f"[gen-media] {msg}", flush=True)


def run(cmd: list[str]) -> None:
    say("  " + " ".join(cmd))
    r = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
                       check=False)
    if r.returncode != 0:
        raise SystemExit(f"ffmpeg 失败（{r.returncode}）：\n{r.stderr.decode('utf-8', 'replace')}")


def write_asset(path: str, payloads: list[bytes]) -> int:
    with open(path, "wb") as f:
        for p in payloads:
            f.write(struct.pack("<I", len(p)))
            f.write(p)
    size = sum(len(p) for p in payloads)
    say(f"  {os.path.basename(path)}: {len(payloads)} 帧 / {size} 字节载荷")
    return size


# --------------------------------------------------------------------------- VP8

def gen_vp8(tmp: str) -> list[bytes]:
    """libvpx 编码 → IVF 容器 → 逐帧解包。

    IVF 头（FFmpeg 原始布局，16 位字段）：
    `DKIF`(4) + version(u16) + header_size(u16) + codec 4CC(4) + width(u16)
    + height(u16) + tb_num(u16) + tb_den(u16) + frame_count(u32) + unused(u32)
    + start_time(u32) = 32 字节。之后每帧 = size(u32 LE) + timestamp(u64 LE)
    + 载荷。

    字段宽度必须按 16 位读：`header_size` 是 u16 在偏移 6，若按 u32 读成
    4 字节，值会带上 `codec 4CC`（"VP80"），第一个"帧"就变成 8 亿字节，
    直接判截断。已对 ffmpeg 8.0.1（gyan.dev essentials）实测：头 32 字节、
    codec 在偏移 8、width/height 为 u16。
    """
    say("VP8（libvpx，每帧关键帧）")
    ivf = os.path.join(tmp, "out.ivf")
    run([
        "ffmpeg", "-y", "-f", "lavfi",
        "-i", f"testsrc=size={WIDTH}x{HEIGHT}:rate={FPS}",
        "-frames:v", str(FRAMES),
        "-c:v", "libvpx", "-b:v", VP8_BITRATE,
        "-pix_fmt", "yuv420p",
        "-g", "1", "-cpu-used", "5",
        "-f", "ivf", ivf,
    ])
    with open(ivf, "rb") as f:
        data = f.read()
    if data[:4] != b"DKIF":
        raise SystemExit(f"IVF 头不对：{data[:4]!r}")
    hdr_len = struct.unpack_from("<H", data, 6)[0]
    codec4 = data[8:12]
    if not (32 <= hdr_len <= 256) or hdr_len > len(data):
        raise SystemExit(f"IVF header_size 不合理：{hdr_len}（文件 {len(data)} 字节）")
    say(f"  IVF codec={codec4.decode('latin1')!r} header_size={hdr_len}")
    off = hdr_len
    out: list[bytes] = []
    while off + 12 <= len(data):
        size = struct.unpack_from("<I", data, off)[0]
        off += 12
        if off + size > len(data):
            raise SystemExit(f"IVF 截断（第 {len(out) + 1} 帧，size={size}）")
        out.append(data[off:off + size])
        off += size
    if off != len(data):
        raise SystemExit(f"IVF 尾部有残留 {len(data) - off} 字节（切帧不对）")
    if not out:
        raise SystemExit("IVF 里没有帧")
    # 关键帧标志位是 VP8 载荷首字节的 bit4（0x10）
    kf = sum(1 for p in out if p and (p[0] & 0x10))
    say(f"  关键帧 {kf}/{len(out)}")
    return out


# --------------------------------------------------------------------------- H.264


def _scan_startcodes(annexb: bytes) -> list[tuple[int, int]]:
    """扫出所有 Annex B 起始码，返回 [(起始码位置, 起始码长度)]。"""
    out: list[tuple[int, int]] = []
    i = 0
    while i < len(annexb) - 2:
        if annexb[i] == 0 and annexb[i + 1] == 0:
            if annexb[i + 2] == 1:
                out.append((i, 3))
                i += 3
                continue
            if i + 3 < len(annexb) and annexb[i + 2] == 0 and annexb[i + 3] == 1:
                out.append((i, 4))
                i += 4
                continue
        i += 1
    return out


def gen_h264(tmp: str) -> list[bytes]:
    """x264 编码 → Annex B → 按 IDR 边界切成"SPS+PPS(+AUD)+IDR"帧。

    H264Payloader 认 Annex B 起始码（`next_ind` 找 `00 00 00 01` /
    `00 00 01`），并把 SPS/PPS 拼成 STAP-A 与同一帧的 IDR 一起发。所以
    每帧必须是完整的 Annex B NALU 序列，且**含 IDR**——没有 IDR 的组
    （`keyint=1` 之外的关键帧间隔帧、或首帧 AUD 之前的 SPS/PPS 残留）
    会发给浏览器却解不出画面。

    `keyint=1` 让 x264 每帧都输出 SPS+PPS+IDR，任何一帧都能独立解码，
    适合 demo 的循环回喂。
    """
    say("H.264（libx264，每帧 SPS+PPS+IDR）")
    h264 = os.path.join(tmp, "out.264")
    run([
        "ffmpeg", "-y", "-f", "lavfi",
        "-i", f"testsrc=size={WIDTH}x{HEIGHT}:rate={FPS}",
        "-frames:v", str(FRAMES),
        "-c:v", "libx264", "-preset", "veryfast",
        "-b:v", H264_BITRATE, "-x264-params", "keyint=1:min-keyint=1",
        "-pix_fmt", "yuv420p",
        "-f", "h264", h264,
    ])
    with open(h264, "rb") as f:
        annexb = f.read()

    starts = _scan_startcodes(annexb)
    if not starts:
        raise SystemExit("Annex B 里找不到起始码")

    groups: list[bytes] = []
    cur = bytearray()
    for i, (pos, ln) in enumerate(starts):
        end = starts[i + 1][0] if i + 1 < len(starts) else len(annexb)
        cur.extend(annexb[pos:end])
        if annexb[pos + ln] & 0x1F == 5:  # IDR 收口 → 这一组可交付
            groups.append(bytes(cur))
            cur = bytearray()

    if not groups:
        raise SystemExit("H.264 里没有含 IDR 的帧")
    say(f"  {len(groups)} 帧，每帧含 SPS/PPS+IDR（STAP-A 由 packetizer 拼）")
    return groups


# --------------------------------------------------------------------------- Opus

def gen_opus(tmp: str) -> list[bytes]:
    """libopus 编码 → OGG → 解出每个 20ms Opus 包。

    OGG 页：`OggS` + version(1) + header_type(1) + granule(8) + serial(4)
    + page_seq(4) + crc(4) + page_segments(1) + segment_table + data。
    包边界：segment 长度 < 255 收口；== 255 继续累加。

    第一页里是 OpusHead（laced）与空注释包（lacing 0），都不是音频载荷，
    跳过。其余页面里每个包就是一个 Opus 帧。
    """
    say("Opus（libopus，20ms）")
    ogg = os.path.join(tmp, "out.ogg")
    run([
        "ffmpeg", "-y", "-f", "lavfi",
        "-i", f"sine=frequency=440:sample_rate=48000:duration={FRAMES * 0.02}",
        "-ar", "48000", "-ac", "1",
        "-c:a", "libopus", "-b:a", OPUS_BITRATE, "-frame_duration", "20",
        "-f", "ogg", ogg,
    ])
    with open(ogg, "rb") as f:
        data = f.read()

    off = 0
    pages_raw = []
    while off + 27 <= len(data):
        if data[off:off + 4] != b"OggS":
            raise SystemExit("OGG 页头不对")
        page_seg = data[off + 26]
        seg_off = off + 27
        seg_table = data[seg_off:seg_off + page_seg]
        body_start = seg_off + page_seg
        body_len = sum(255 if s == 255 else s for s in seg_table)
        pages_raw.append((data[body_start:body_start + body_len], list(seg_table)))
        off = body_start + body_len

    # 按 lacing 切包，**跨页续传必须合并**：
    # 页内最后一个 packet 若以 lacing 255 收尾，它没写完，剩余字节在下一
    # 页开头（下一页以 lacing 0 起头）。按页切开会得到半包 + 一个
    # OpusTags 前缀的假包（实测第一包是 OpusTags 的字节）。
    all_packets: list[bytes] = []
    cur = bytearray()
    cur_open = False  # 当前 buffer 是否还是一个未写完的包
    for page_body, seg_table in pages_raw:
        pos = 0
        i = 0
        while i < len(seg_table):
            size = 0
            while i < len(seg_table):
                size += seg_table[i]
                if seg_table[i] != 255:
                    i += 1
                    break
                i += 1
            take = min(size, len(page_body) - pos)
            cur.extend(page_body[pos:pos + take])
            pos += take
            if size != 255:  # 这一包到此写完
                all_packets.append(bytes(cur))
                cur = bytearray()
                cur_open = False
            else:  # 跨页续传：留着到下一页接着写
                cur_open = True
        if cur_open and cur:
            say(f"  跨页续传包（{len(cur)} 字节，已并入）")
    if cur_open and cur:
        all_packets.append(bytes(cur))

    # 丢掉 OpusHead / 注释页残留：OpusHead 以 b"OpusHead" 开头，
    # 注释页是 b"OpusTags"（带 Lavf 尾巴）。剩下的就是音频载荷。
    audio = [
        p
        for p in all_packets
        if p
        and not p.startswith(b"OpusHead")
        and not p.startswith(b"OpusTags")
    ]
    if not audio:
        raise SystemExit("OGG 里没有 Opus 音频包")
    sizes = sorted(len(p) for p in audio)
    say(
        f"  {len(audio)} 个 20ms 包（已跳过 OpusHead / OpusTags；"
        f"包大小 {sizes[0]}..{sizes[-1]} 字节）"
    )
    return audio


def main() -> int:
    ff = shutil.which("ffmpeg")
    if not ff:
        say("找不到 ffmpeg，先安装 ffmpeg 再跑本脚本")
        return 1
    say(f"ffmpeg = {ff}")
    os.makedirs(OUT_DIR, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="qm-media-") as tmp:
        say(f"目标分辨率 {WIDTH}x{HEIGHT}@{FPS}fps / {FRAMES} 帧")
        total = 0
        total += write_asset(os.path.join(OUT_DIR, "vp8.bin"), gen_vp8(tmp))
        total += write_asset(os.path.join(OUT_DIR, "h264.bin"), gen_h264(tmp))
        total += write_asset(os.path.join(OUT_DIR, "opus.bin"), gen_opus(tmp))
    say(f"完成，总载荷 {total} 字节 → {OUT_DIR}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
