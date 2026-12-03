#!/usr/bin/env node
// FreeDrop 图标生成脚本（无第三方依赖）。
//
//   node design/icon/build-icons.mjs              只重新生成 SVG（全部方案 + 当前方案的源文件）
//   node design/icon/build-icons.mjs e --apply    以方案 e 为准，生成 SVG 并调用 `cargo tauri icon` 写入工程
//   node design/icon/build-icons.mjs --previews   额外渲染预览 PNG（需要 cargo-tauri）
//
// 方案（视觉方向 E：暖纸色、墨色、青绿唯一强调色）：
//   a = 水位  b = 三形  c = 交集  d = 水滴  e = 倒水滴（当前采用）
// 所有图形都在 1024×1024 画布上定义，图形居中于 (512, 512)。

import { execFileSync } from "node:child_process";
import { readFileSync, mkdirSync, writeFileSync, rmSync, copyFileSync, existsSync, readdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const desktop = resolve(here, "../..");
const tauriDir = join(desktop, "src-tauri");

// 与界面方向 E 同一套颜色。
const P = {
  paper: "#FBFAF7", // 亮色底
  ink: "#1C1B18", // 墨色字 / 暗色底
  teal: "#0F766E", // 亮色强调
  tealB: "#2DD4BF", // 暗色强调（放在墨色底板上）
  amberB: "#E0A54A", // “等你决定”（暗色）
};
const INK_EDGE = "rgba(238,236,230,.16)"; // 墨色底板的淡亮边，免得在深色任务栏上融掉
const TRAY_DARK = P.ink; // 浅色任务栏 / macOS 模板图标
const TRAY_LIGHT = "#ffffff"; // 深色任务栏

// ---- 几何 ----
const f1 = (n) => +n.toFixed(1);
const circle = (cx, cy, r) => `M${cx - r} ${cy}a${r} ${r} 0 1 0 ${2 * r} 0a${r} ${r} 0 1 0 ${-2 * r} 0Z`;
const rrect = (x, y, w, h, r) =>
  `M${x + r} ${y}H${x + w - r}a${r} ${r} 0 0 1 ${r} ${r}V${y + h - r}a${r} ${r} 0 0 1 ${-r} ${r}H${x + r}a${r} ${r} 0 0 1 ${-r} ${-r}V${y + r}a${r} ${r} 0 0 1 ${r} ${-r}Z`;
/** 几何水滴：半径 R 的圆加一个直角尖（旋转 45° 的方块，三个角是整圆）。down = 尖角朝下。 */
const drop = (cx, cy, R, down = false) => {
  const k = R * Math.SQRT1_2;
  const s = down ? 1 : -1;
  const [x1, x2] = down ? [cx - k, cx + k] : [cx + k, cx - k];
  return `M${cx} ${f1(cy + s * R * Math.SQRT2)}L${f1(x1)} ${f1(cy + s * k)}A${R} ${R} 0 1 1 ${f1(x2)} ${f1(cy + s * k)}Z`;
};
/** 形状内部从 level 往下涂满（“色块从底部上涨”）。 */
const filled = (id, d, level, color) => `
    <clipPath id="${id}"><path d="${d}"/></clipPath>
    <rect x="0" y="${level}" width="1024" height="${1024 - level}" fill="${color}" clip-path="url(#${id})"/>`;
/** 描边形状 + 底部涨起的色块。 */
const vessel = (id, d, level, fill, stroke, width) => `${filled(id, d, level, fill)}
    <path d="${d}" fill="none" stroke="${stroke}" stroke-width="${width}" stroke-linejoin="round"/>`;
/** 同一个“描边 + 涨起”图形的 Android VectorDrawable（通知栏图标用，系统会着色）。 */
const vesselVector = (d, level, width) => `
    <group android:pivotX="512" android:pivotY="512" android:scaleX="0.94" android:scaleY="0.94">
        <group>
            <clip-path android:pathData="${d}" />
            <path
                android:fillColor="#FFFFFFFF"
                android:pathData="M0,${level}H1024V1024H0Z" />
        </group>
        <path
            android:fillColor="#00000000"
            android:strokeColor="#FFFFFFFF"
            android:strokeWidth="${width}"
            android:strokeLineJoin="round"
            android:pathData="${d}" />
    </group>`;

/**
 * 每个方案：
 *   tile         底板颜色（应用图标的圆角方底、Android 自适应背景）
 *   glyph(id)    彩色图形，配合 64..960 的圆角方底
 *   small(id)    16/24px 用的加粗版，配合 16..1008 的满版底板
 *   mono(c, id)  单色加粗版：托盘、Android 单色层
 *   vector()     Android 通知栏图标（VectorDrawable 内容，可选）
 * id 用来给 clipPath 起不重复的名字（同一张 SVG 里放多份时需要）。
 */
const OPTIONS = {
  a: {
    name: "level",
    title: "水位",
    tile: P.teal,
    glyph: (id) => vessel(id, circle(512, 512, 268), 548, P.paper, P.paper, 60),
    small: (id) => vessel(id, circle(512, 512, 330), 540, P.paper, P.paper, 112),
    mono: (c, id) => vessel(id, circle(512, 512, 400), 540, c, c, 112),
  },
  b: {
    name: "shapes",
    title: "三形",
    tile: P.ink,
    edge: INK_EDGE,
    glyph: () => `
    <path d="${circle(340, 340, 140)}" fill="${P.tealB}"/>
    <path d="M684 206L824 480H544Z" fill="${P.amberB}"/>
    <path d="${rrect(200, 544, 280, 280, 64)}" fill="${P.paper}"/>
    <rect x="544" y="684" width="280" height="140" fill="${P.tealB}"/>`,
    small: () => `
    <path d="${circle(300, 300, 190)}" fill="${P.tealB}"/>
    <path d="M724 110L914 490H534Z" fill="${P.amberB}"/>
    <path d="${rrect(110, 534, 380, 380, 80)}" fill="${P.paper}"/>
    <rect x="534" y="724" width="380" height="190" fill="${P.tealB}"/>`,
    mono: (c) => `
    <path d="${circle(262, 262, 222)}" fill="${c}"/>
    <path d="M762 40L984 484H540Z" fill="${c}"/>
    <path d="${rrect(40, 540, 444, 444, 96)}" fill="${c}"/>
    <rect x="540" y="762" width="444" height="222" fill="${c}"/>`,
  },
  c: {
    name: "overlap",
    title: "交集",
    tile: P.paper,
    edge: "rgba(28,27,24,.12)",
    glyph: (id) => `
    <path d="${rrect(436, 436, 360, 360, 76)}" fill="${P.ink}"/>
    <path d="${circle(412, 412, 200)}" fill="${P.teal}"/>
    <clipPath id="${id}"><path d="${rrect(436, 436, 360, 360, 76)}"/></clipPath>
    <path d="${circle(412, 412, 200)}" fill="${P.paper}" clip-path="url(#${id})"/>`,
    small: (id) => `
    <path d="${rrect(420, 420, 480, 480, 100)}" fill="${P.ink}"/>
    <path d="${circle(380, 380, 270)}" fill="${P.teal}"/>
    <clipPath id="${id}"><path d="${rrect(420, 420, 480, 480, 100)}"/></clipPath>
    <path d="${circle(380, 380, 270)}" fill="${P.paper}" clip-path="url(#${id})"/>`,
    mono: (c) => `
    <path fill-rule="evenodd" fill="${c}" d="${circle(330, 330, 290)}${rrect(400, 400, 584, 584, 120)}"/>`,
  },
  d: {
    name: "drop",
    title: "水滴",
    tile: P.ink,
    edge: INK_EDGE,
    glyph: (id) => vessel(id, drop(512, 590, 236), 600, P.tealB, P.paper, 56),
    small: (id) => vessel(id, drop(512, 620, 300), 600, P.tealB, P.paper, 100),
    mono: (c, id) => vessel(id, drop(512, 620, 330), 610, c, c, 110),
    vector: () => vesselVector(drop(512, 620, 330), 610, 110),
  },
  e: {
    name: "drop-down",
    title: "倒水滴",
    tile: P.ink,
    edge: INK_EDGE,
    glyph: (id) => vessel(id, drop(512, 466, 236, true), 556, P.tealB, P.paper, 56),
    small: (id) => vessel(id, drop(512, 446, 300, true), 556, P.tealB, P.paper, 100),
    mono: (c, id) => vessel(id, drop(512, 436, 330, true), 556, c, c, 110),
    vector: () => vesselVector(drop(512, 436, 330, true), 556, 110),
  },
};

const svg = (body, size = 1024) =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${size} ${size}" width="${size}" height="${size}">${body}\n</svg>\n`;

const edge = (opt, w) => (opt.edge ? ` stroke="${opt.edge}" stroke-width="${w}"` : "");

/** 完整应用图标：圆角方底（四周留 64px 透明边）+ 彩色图形。 */
const appIconBody = (key, id = "g") => `
  <rect x="64" y="64" width="896" height="896" rx="208" fill="${OPTIONS[key].tile}"${edge(OPTIONS[key], 8)}/>${OPTIONS[key].glyph(id)}`;

/** 16/24px 专用简化版：底板铺满画布、图形加粗，避免细节糊成一团。 */
const smallIconBody = (key, id = "g") => `
  <rect x="16" y="16" width="992" height="992" rx="230" fill="${OPTIONS[key].tile}"${edge(OPTIONS[key], 24)}/>${OPTIONS[key].small(id)}`;

/** 用若干 PNG 组装 .ico（PNG 内嵌条目，Vista 及以后均支持）。 */
function writeIco(entries, outPath) {
  const header = Buffer.alloc(6 + 16 * entries.length);
  header.writeUInt16LE(0, 0);
  header.writeUInt16LE(1, 2);
  header.writeUInt16LE(entries.length, 4);
  let offset = header.length;
  entries.forEach(({ size, data }, i) => {
    const o = 6 + 16 * i;
    header.writeUInt8(size >= 256 ? 0 : size, o);
    header.writeUInt8(size >= 256 ? 0 : size, o + 1);
    header.writeUInt16LE(1, o + 4);
    header.writeUInt16LE(32, o + 6);
    header.writeUInt32LE(data.length, o + 8);
    header.writeUInt32LE(offset, o + 12);
    offset += data.length;
  });
  writeFileSync(outPath, Buffer.concat([header, ...entries.map((e) => e.data)]));
}

/** Android 自适应图标前景：彩色图形缩到 0.70，落在中央 66/108 安全区内。 */
const androidFg = (key) => `
  <g transform="translate(512 512) scale(0.70) translate(-512 -512)">${OPTIONS[key].glyph("g")}
  </g>`;

/** Android 单色层（Android 13 主题图标）：单色加粗版缩到 0.56。 */
const androidMono = (key) => `
  <g transform="translate(512 512) scale(0.56) translate(-512 -512)">${OPTIONS[key].mono("#ffffff", "g")}
  </g>`;

/** Android 旧式圆形图标（API 25 及以下才会用到）。 */
const androidRound = (key) => `
  <circle cx="512" cy="512" r="480" fill="${OPTIONS[key].tile}"${edge(OPTIONS[key], 8)}/>
  <g transform="translate(512 512) scale(0.86) translate(-512 -512)">${OPTIONS[key].glyph("g")}
  </g>`;

const androidBg = (key) => `
  <rect width="1024" height="1024" fill="${OPTIONS[key].tile}"/>`;

/** Android 通知栏图标（24dp 单色矢量，系统着色）。 */
const statusIconXml = (key) => `<?xml version="1.0" encoding="utf-8"?>
<!-- Status bar icon (monochrome; the system tints it). Generated by
     apps/desktop/design/icon/build-icons.mjs (option ${key}: ${OPTIONS[key].name}), do not edit by hand. -->
<vector xmlns:android="http://schemas.android.com/apk/res/android"
    android:width="24dp"
    android:height="24dp"
    android:viewportWidth="1024"
    android:viewportHeight="1024">${OPTIONS[key].vector()}
</vector>
`;

function writeSources(key) {
  const opt = OPTIONS[key];
  const src = join(here, "src");
  mkdirSync(src, { recursive: true });
  writeFileSync(join(src, "app-icon.svg"), svg(appIconBody(key)));
  writeFileSync(join(src, "app-icon-small.svg"), svg(smallIconBody(key)));
  writeFileSync(join(src, "android-fg.svg"), svg(androidFg(key)));
  writeFileSync(join(src, "android-bg.svg"), svg(androidBg(key)));
  writeFileSync(join(src, "android-monochrome.svg"), svg(androidMono(key)));
  writeFileSync(join(src, "android-legacy-round.svg"), svg(androidRound(key)));
  writeFileSync(join(src, "tray-light.svg"), svg(opt.mono(TRAY_LIGHT, "g")));
  writeFileSync(join(src, "tray-dark.svg"), svg(opt.mono(TRAY_DARK, "g")));
  writeFileSync(
    join(src, "icon-manifest.json"),
    JSON.stringify(
      {
        default: "app-icon.svg",
        bg_color: opt.tile,
        android_bg: "android-bg.svg",
        android_fg: "android-fg.svg",
        android_fg_scale: 100,
        android_monochrome: "android-monochrome.svg",
      },
      null,
      2,
    ) + "\n",
  );
  // 网页 favicon（浏览器预览 / dev 模式用），去掉透明边让它在标签页里更大。
  writeFileSync(
    join(desktop, "public", "favicon.svg"),
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="64 64 896 896">${appIconBody(key)}\n</svg>\n`,
  );
  return src;
}

function writeOptions() {
  const dir = join(here, "options");
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  for (const [key, opt] of Object.entries(OPTIONS)) {
    writeFileSync(join(dir, `option-${key}-${opt.name}.svg`), svg(appIconBody(key)));
  }
}

/** 全部方案的对比图：每行一个方案，左半浅色背景、右半深色背景；256/96/48/32 用标准版，24/16 用简化版，最后是单色托盘版。 */
function comparisonSheet() {
  const keys = Object.keys(OPTIONS);
  const W = 1800;
  const rowH = W / keys.length;
  const sizes = [256, 96, 48, 32, 24, 16];
  let body = `
  <rect width="${W}" height="${W}" fill="${P.paper}"/>
  <rect x="${W / 2}" width="${W / 2}" height="${W}" fill="#1f1f1f"/>`;
  keys.forEach((key, row) => {
    for (const half of [0, 1]) {
      let x = half * (W / 2) + 50;
      const cy = row * rowH + rowH / 2;
      for (const s of sizes) {
        const id = `g${key}${half}${s}`;
        const inner = s <= 24 ? smallIconBody(key, id) : appIconBody(key, id);
        body += `
  <svg x="${x}" y="${cy - s / 2}" width="${s}" height="${s}" viewBox="0 0 1024 1024">${inner}
  </svg>`;
        x += s + 44;
      }
      body += `
  <svg x="${x}" y="${cy - 16}" width="32" height="32" viewBox="0 0 1024 1024">${OPTIONS[key].mono(
    half ? TRAY_LIGHT : TRAY_DARK,
    `m${key}${half}`,
  )}
  </svg>`;
    }
  });
  return svg(body, W);
}

/** 把真实渲染出的小尺寸 PNG 用最近邻放大排在一起，检查像素级清晰度。rows: [[png, ...], ...] */
function zoomSheet(rows) {
  const cell = 200;
  const gap = 24;
  const W = 40 + Math.max(4, rows.length) * (cell + gap);
  let body = `
  <rect width="${W}" height="${W}" fill="#F3F1EB"/>`;
  rows.forEach((row, r) => {
    row.forEach((png, i) => {
      const uri = "data:image/png;base64," + readFileSync(png).toString("base64");
      body += `
  <image x="${20 + i * (cell + gap)}" y="${20 + r * (cell + gap)}" width="${cell}" height="${cell}" image-rendering="optimizeSpeed" href="${uri}"/>`;
    });
  });
  return { text: svg(body, W), W };
}

function tauriIcon(args) {
  execFileSync("cargo", ["tauri", "icon", ...args], { cwd: desktop, stdio: "inherit" });
}

function renderPng(svgPath, size, outPng) {
  const tmp = join(here, ".tmp-render");
  rmSync(tmp, { recursive: true, force: true });
  execFileSync("cargo", ["tauri", "icon", svgPath, "-p", String(size), "-o", tmp], { cwd: desktop, stdio: "ignore" });
  const produced = readdirSync(tmp).find((f) => f.endsWith(".png"));
  copyFileSync(join(tmp, produced), outPng);
  rmSync(tmp, { recursive: true, force: true });
}

const argv = process.argv.slice(2);
const key = argv.find((a) => a in OPTIONS) ?? "e";
const apply = argv.includes("--apply");
const previews = argv.includes("--previews");

writeOptions();
const src = writeSources(key);
console.log(`SVG 已生成，当前方案：${key}（${OPTIONS[key].title}）`);

if (previews) {
  const dir = join(here, "previews");
  mkdirSync(dir, { recursive: true });
  const sheet = join(dir, "comparison.svg");
  writeFileSync(sheet, comparisonSheet());
  renderPng(sheet, 1800, join(dir, "comparison.png"));
  // 小尺寸像素检查：每行一个方案，依次是 16 / 24（简化版）、32（标准版）、16（单色）。
  const tmp = join(here, ".tmp-small");
  mkdirSync(tmp, { recursive: true });
  const rows = Object.keys(OPTIONS).map((k) => {
    const files = {
      small: svg(smallIconBody(k)),
      app: svg(appIconBody(k)),
      mono: svg(OPTIONS[k].mono(TRAY_DARK, "g")),
    };
    for (const [n, text] of Object.entries(files)) writeFileSync(join(tmp, `${k}-${n}.svg`), text);
    return [
      ["small", 16],
      ["small", 24],
      ["app", 32],
      ["mono", 16],
    ].map(([n, size]) => {
      const out = join(tmp, `${k}-${n}-${size}.png`);
      renderPng(join(tmp, `${k}-${n}.svg`), size, out);
      return out;
    });
  });
  const zoom = zoomSheet(rows);
  writeFileSync(join(tmp, "zoom.svg"), zoom.text);
  renderPng(join(tmp, "zoom.svg"), zoom.W, join(dir, "small-sizes-zoom.png"));
  rmSync(tmp, { recursive: true, force: true });
}

if (apply) {
  tauriIcon([join(src, "icon-manifest.json")]);
  // 托盘单色图标：macOS 用 tray-dark-32 作模板图标（见 tray.rs），其余备用。
  const trayDir = join(tauriDir, "icons", "tray");
  mkdirSync(trayDir, { recursive: true });
  for (const tone of ["light", "dark"]) {
    for (const size of [16, 32, 64]) {
      renderPng(join(src, `tray-${tone}.svg`), size, join(trayDir, `tray-${tone}-${size}.png`));
    }
  }
  // Android：tauri icon 合成的旧式图标会把前景裁掉一圈，这里用自己的版本覆盖；
  // 并把 gen/android 里的 mipmap 同步一份到 icons/android（gen/ 被重新生成时可拷回）。
  const res = join(tauriDir, "gen", "android", "app", "src", "main", "res");
  const densities = { mdpi: 48, hdpi: 72, xhdpi: 96, xxhdpi: 144, xxxhdpi: 192 };
  if (existsSync(res)) {
    for (const [d, size] of Object.entries(densities)) {
      renderPng(join(src, "app-icon.svg"), size, join(res, `mipmap-${d}`, "ic_launcher.png"));
      renderPng(join(src, "android-legacy-round.svg"), size, join(res, `mipmap-${d}`, "ic_launcher_round.png"));
    }
    for (const d of [...Object.keys(densities), "anydpi-v26"]) {
      const from = join(res, `mipmap-${d}`);
      const to = join(tauriDir, "icons", "android", `mipmap-${d}`);
      mkdirSync(to, { recursive: true });
      for (const f of readdirSync(from)) copyFileSync(join(from, f), join(to, f));
    }
    if (OPTIONS[key].vector) {
      writeFileSync(join(res, "drawable", "ic_stat_freedrop.xml"), statusIconXml(key));
    } else {
      console.warn(`方案 ${key} 没有定义通知栏矢量图标，ic_stat_freedrop.xml 未更新`);
    }
  }

  // 重新组装 icon.ico：16/24px 用简化版，其余尺寸用标准版（顺序与 tauri icon 一致，32px 在最前）。
  const icoTmp = join(here, ".tmp-ico");
  mkdirSync(icoTmp, { recursive: true });
  const entries = [32, 16, 24, 48, 64, 256].map((size) => {
    const out = join(icoTmp, `${size}.png`);
    renderPng(join(src, size <= 24 ? "app-icon-small.svg" : "app-icon.svg"), size, out);
    return { size, data: readFileSync(out) };
  });
  writeIco(entries, join(tauriDir, "icons", "icon.ico"));
  rmSync(icoTmp, { recursive: true, force: true });
  if (!existsSync(join(tauriDir, "icons", "icon.ico"))) throw new Error("icon.ico 未生成");
  console.log("已写入 src-tauri/icons");
}
