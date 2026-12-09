#!/usr/bin/env node
// 生成星图应用图标源图（1024x1024 PNG），随后可用 `pnpm tauri icon` 生成各尺寸。
// 不依赖任何第三方图像库：手写 PNG 编码（RGBA + zlib）。

import { deflateSync } from "node:zlib";
import { writeFileSync, mkdirSync } from "node:fs";
import { resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const SIZE = 1024;
const outPath = resolve(dirname(fileURLToPath(import.meta.url)), "../src-tauri/icons/source.png");

const pixels = new Uint8Array(SIZE * SIZE * 4);

function setPixel(x, y, r, g, b, a) {
  const index = (y * SIZE + x) * 4;
  pixels[index] = r;
  pixels[index + 1] = g;
  pixels[index + 2] = b;
  pixels[index + 3] = a;
}

function lerp(a, b, t) {
  return Math.round(a + (b - a) * t);
}

// 背景：深色圆角方块 + 渐变
const radius = 220;
for (let y = 0; y < SIZE; y += 1) {
  for (let x = 0; x < SIZE; x += 1) {
    // 圆角矩形距离
    const cx = Math.min(Math.max(x, radius), SIZE - radius);
    const cy = Math.min(Math.max(y, radius), SIZE - radius);
    const dx = x - cx;
    const dy = y - cy;
    const inside = dx * dx + dy * dy <= radius * radius;
    if (!inside) {
      setPixel(x, y, 0, 0, 0, 0);
      continue;
    }
    const t = (x / SIZE) * 0.55 + (y / SIZE) * 0.45;
    const r = lerp(0x12, 0x2a, t);
    const g = lerp(0x16, 0x1d, t);
    const b = lerp(0x24, 0x3f, t);
    const edge = Math.min(x, y, SIZE - 1 - x, SIZE - 1 - y);
    const alpha = edge < 2 ? 0 : 255;
    setPixel(x, y, r, g, b, alpha);
  }
}

// 星形（五角星，带发光）
function star(cx, cy, outer, inner, points = 5, rotation = -Math.PI / 2) {
  const vertices = [];
  for (let i = 0; i < points * 2; i += 1) {
    const r = i % 2 === 0 ? outer : inner;
    const angle = rotation + (Math.PI * i) / points;
    vertices.push([cx + Math.cos(angle) * r, cy + Math.sin(angle) * r]);
  }
  return vertices;
}

function pointInPolygon(x, y, polygon) {
  let inside = false;
  for (let i = 0, j = polygon.length - 1; i < polygon.length; j = i, i += 1) {
    const [xi, yi] = polygon[i];
    const [xj, yj] = polygon[j];
    const intersect = yi > y !== yj > y && x < ((xj - xi) * (y - yi)) / (yj - yi) + xi;
    if (intersect) inside = !inside;
  }
  return inside;
}

const polygon = star(SIZE / 2, SIZE / 2 - 20, 330, 140);

// 光晕
for (let y = 0; y < SIZE; y += 1) {
  for (let x = 0; x < SIZE; x += 1) {
    const dist = Math.hypot(x - SIZE / 2, y - SIZE / 2);
    if (dist < 470) {
      const glow = Math.max(0, 1 - dist / 470) ** 2;
      const index = (y * SIZE + x) * 4;
      if (pixels[index + 3] > 0) {
        pixels[index] = Math.min(255, pixels[index] + Math.round(60 * glow));
        pixels[index + 1] = Math.min(255, pixels[index + 1] + Math.round(70 * glow));
        pixels[index + 2] = Math.min(255, pixels[index + 2] + Math.round(150 * glow));
      }
    }
  }
}

for (let y = 0; y < SIZE; y += 1) {
  for (let x = 0; x < SIZE; x += 1) {
    if (pointInPolygon(x, y, polygon)) {
      const t = (x - (SIZE / 2 - 330)) / 660;
      const r = lerp(0x9f, 0x6f, Math.min(1, Math.max(0, t)));
      const g = lerp(0x8c, 0xb4, Math.min(1, Math.max(0, t)));
      const b = 0xff;
      setPixel(x, y, r, g, b, 255);
    }
  }
}

// 小星点
for (const [sx, sy, size] of [
  [250, 300, 10],
  [790, 340, 7],
  [700, 760, 9],
  [320, 720, 6],
]) {
  for (let y = -size; y <= size; y += 1) {
    for (let x = -size; x <= size; x += 1) {
      const dist = Math.hypot(x, y);
      if (dist <= size) {
        const alpha = Math.round(255 * (1 - dist / size) ** 1.5);
        if (alpha <= 0) continue;
        setPixel(sx + x, sy + y, 0xff, 0xff, 0xff, alpha);
      }
    }
  }
}

// --- PNG 编码 ---
function crc32(buffer) {
  let crc = 0xffffffff;
  for (const byte of buffer) {
    crc ^= byte;
    for (let i = 0; i < 8; i += 1) {
      crc = crc & 1 ? (crc >>> 1) ^ 0xedb88320 : crc >>> 1;
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function chunk(type, data) {
  const typeBuffer = Buffer.from(type, "ascii");
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length, 0);
  const crcBuffer = Buffer.alloc(4);
  crcBuffer.writeUInt32BE(crc32(Buffer.concat([typeBuffer, data])), 0);
  return Buffer.concat([length, typeBuffer, data, crcBuffer]);
}

const raw = Buffer.alloc((SIZE * 4 + 1) * SIZE);
for (let y = 0; y < SIZE; y += 1) {
  raw[y * (SIZE * 4 + 1)] = 0; // filter: none
  for (let x = 0; x < SIZE; x += 1) {
    const src = (y * SIZE + x) * 4;
    const dst = y * (SIZE * 4 + 1) + 1 + x * 4;
    raw[dst] = pixels[src];
    raw[dst + 1] = pixels[src + 1];
    raw[dst + 2] = pixels[src + 2];
    raw[dst + 3] = pixels[src + 3];
  }
}

const ihdr = Buffer.alloc(13);
ihdr.writeUInt32BE(SIZE, 0);
ihdr.writeUInt32BE(SIZE, 4);
ihdr[8] = 8; // bit depth
ihdr[9] = 6; // RGBA
ihdr[10] = 0;
ihdr[11] = 0;
ihdr[12] = 0;

const png = Buffer.concat([
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
  chunk("IHDR", ihdr),
  chunk("IDAT", deflateSync(raw, { level: 9 })),
  chunk("IEND", Buffer.alloc(0)),
]);

mkdirSync(dirname(outPath), { recursive: true });
writeFileSync(outPath, png);
console.log(`图标源图已生成：${outPath}（${png.length} bytes）`);
