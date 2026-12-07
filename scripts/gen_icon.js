
// scripts/gen_icon.js - Generate assets/icon.ico (multi-size, BMP-encoded, no deps).
// Design: blue rounded square + three white memory bars. Run: node scripts/gen_icon.js
const fs = require("fs");
const path = require("path");

function drawIcon(S) {
  const rgba = new Uint8Array(S * S * 4);
  const radius = S * 0.22;
  for (let y = 0; y < S; y++) {
    for (let x = 0; x < S; x++) {
      const cx = Math.min(Math.max(x + 0.5, radius), S - radius);
      const cy = Math.min(Math.max(y + 0.5, radius), S - radius);
      const dx = x + 0.5 - cx, dy = y + 0.5 - cy;
      if (dx * dx + dy * dy > radius * radius) continue;
      const t = (x + y) / (2 * S);
      const r = Math.round(0x2f + (0x3b - 0x2f) * t);
      const g = Math.round(0x6f + (0x82 - 0x6f) * t);
      const b = Math.round(0xed + (0xf6 - 0xed) * t);
      const i = (y * S + x) * 4;
      rgba[i] = r; rgba[i + 1] = g; rgba[i + 2] = b; rgba[i + 3] = 255;
    }
  }
  const barW = Math.max(1, Math.round(S * 0.13));
  const gap = Math.max(1, Math.round(S * 0.08));
  const totalW = barW * 3 + gap * 2;
  const x0 = Math.round((S - totalW) / 2);
  const bottom = Math.round(S * 0.78);
  const heights = [0.34, 0.5, 0.42].map(h => Math.round(S * h));
  for (let b = 0; b < 3; b++) {
    const bx = x0 + b * (barW + gap);
    const bh = heights[b];
    const by = bottom - bh;
    for (let y = Math.max(0, by); y < Math.min(S, bottom); y++) {
      for (let x = Math.max(0, bx); x < Math.min(S, bx + barW); x++) {
        const i = (y * S + x) * 4;
        rgba[i] = 255; rgba[i + 1] = 255; rgba[i + 2] = 255; rgba[i + 3] = 255;
      }
    }
  }
  return rgba;
}

function encodeBmp(rgba, S) {
  const headerSize = 40;
  const pixelBytes = S * S * 4;
  const andRowBytes = Math.ceil(S / 32) * 4;
  const andBytes = andRowBytes * S;
  const total = headerSize + pixelBytes + andBytes;
  const buf = Buffer.alloc(total);
  let o = 0;
  buf.writeUInt32LE(headerSize, o); o += 4;
  buf.writeInt32LE(S, o); o += 4;
  buf.writeInt32LE(S * 2, o); o += 4;
  buf.writeUInt16LE(1, o); o += 2;
  buf.writeUInt16LE(32, o); o += 2;
  buf.writeUInt32LE(0, o); o += 4;
  buf.writeUInt32LE(pixelBytes, o); o += 4;
  o += 16;
  for (let y = S - 1; y >= 0; y--) {
    for (let x = 0; x < S; x++) {
      const i = (y * S + x) * 4;
      buf[o++] = rgba[i + 2];
      buf[o++] = rgba[i + 1];
      buf[o++] = rgba[i];
      buf[o++] = rgba[i + 3];
    }
  }
  for (let i = 0; i < andBytes; i++) buf[o++] = 0;
  return buf;
}

function encodeIco(images) {
  const count = images.length;
  const headerSize = 6;
  const entrySize = 16;
  let offset = headerSize + entrySize * count;
  const entries = [], datas = [];
  for (const img of images) {
    entries.push({ size: img.size, bytes: img.bmp.length, offset });
    datas.push(img.bmp);
    offset += img.bmp.length;
  }
  const buf = Buffer.alloc(offset);
  let o = 0;
  buf.writeUInt16LE(0, o); o += 2;
  buf.writeUInt16LE(1, o); o += 2;
  buf.writeUInt16LE(count, o); o += 2;
  for (const e of entries) {
    buf.writeUInt8(e.size >= 256 ? 0 : e.size, o); o += 1;
    buf.writeUInt8(e.size >= 256 ? 0 : e.size, o); o += 1;
    buf.writeUInt8(0, o); o += 1;
    buf.writeUInt8(0, o); o += 1;
    buf.writeUInt16LE(1, o); o += 2;
    buf.writeUInt16LE(32, o); o += 2;
    buf.writeUInt32LE(e.bytes, o); o += 4;
    buf.writeUInt32LE(e.offset, o); o += 4;
  }
  for (const d of datas) { d.copy(buf, o); o += d.length; }
  return buf;
}

const sizes = [16, 24, 32, 48, 64, 128, 256];
const images = sizes.map(s => ({ size: s, bmp: encodeBmp(drawIcon(s), s) }));
const ico = encodeIco(images);
const out = path.join(__dirname, "..", "assets", "icon.ico");
fs.mkdirSync(path.dirname(out), { recursive: true });
fs.writeFileSync(out, ico);
console.log("wrote", out, ico.length, "bytes,", sizes.length, "sizes");
