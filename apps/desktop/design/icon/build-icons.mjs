#!/usr/bin/env node
// FreeDrop 图标生成脚本（无第三方依赖）。
//
//   node design/icon/build-icons.mjs            只重新生成 SVG（三个方案 + 当前方案的源文件）
//   node design/icon/build-icons.mjs a --apply  以方案 a 为准，生成 SVG 并调用 `cargo tauri icon` 写入工程
//   node design/icon/build-icons.mjs --previews 额外渲染预览 PNG（需要 cargo-tauri）
//
// 方案：a = 水滴涟漪（推荐）  b = 抛物线投递  c = F 字标
// 所有图形都在 1024×1024 画布上定义，图形居中于 (512, 512)。

import { execFileSync } from "node:child_process";
import { readFileSync, mkdirSync, writeFileSync, rmSync, copyFileSync, existsSync, readdirSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const desktop = resolve(here, "../..");
const tauriDir = join(desktop, "src-tauri");

// 与界面 --accent（浅色 #2f6df6 / 深色 #5b92ff）同一色系。
const BG_FROM = "#62a4ff";
const BG_TO = "#2a5cf0";
const BG_FLAT = "#3f7cf8";

/** 每个方案：glyph(color) 返回 1024 画布上的图形；tray(color) 是为 16px 简化加粗的版本。 */
const OPTIONS = {
  a: {
    name: "drop",
    title: "水滴涟漪",
    glyph: (c) => `
    <path fill="${c}" d="M512 183C462 280 362 375 362 463a150 150 0 0 0 300 0C662 375 562 280 512 183Z"/>
    <path d="M307.200 606.400A250 250 0 0 0 716.800 606.400" fill="none" stroke="${c}" stroke-width="58" stroke-linecap="round"/>
    <path d="M225.300 663.800A350 350 0 0 0 798.700 663.800" fill="none" stroke="${c}" stroke-width="58" stroke-linecap="round" opacity="0.62"/>`,
    tray: (c) => `
    <path fill="${c}" d="M512 40C446 170 312 290 312 410a200 200 0 0 0 400 0C712 290 578 170 512 40Z"/>
    <path d="M132 650A430 430 0 0 0 892 650" fill="none" stroke="${c}" stroke-width="110" stroke-linecap="round"/>`,
  },
  b: {
    name: "toss",
    title: "抛物线投递",
    glyph: (c) => `
    <circle cx="292" cy="664" r="96" fill="${c}"/>
    <circle cx="732" cy="664" r="96" fill="${c}"/>
    <path d="M292 480C292 246 732 246 732 476" fill="none" stroke="${c}" stroke-width="68" stroke-linecap="round"/>
    <path d="M646 398L732 484L818 398" fill="none" stroke="${c}" stroke-width="68" stroke-linecap="round" stroke-linejoin="round"/>`,
    tray: (c) => `
    <circle cx="232" cy="760" r="150" fill="${c}"/>
    <circle cx="792" cy="760" r="150" fill="${c}"/>
    <path d="M232 470C232 110 792 110 792 440" fill="none" stroke="${c}" stroke-width="100" stroke-linecap="round"/>
    <path d="M652 330L792 470L932 330" fill="none" stroke="${c}" stroke-width="100" stroke-linecap="round" stroke-linejoin="round"/>`,
  },
  c: {
    name: "monogram",
    title: "F 字标",
    glyph: (c) => `
    <path d="M368 750V274H672" fill="none" stroke="${c}" stroke-width="112" stroke-linecap="round" stroke-linejoin="round"/>
    <path d="M368 512H520" fill="none" stroke="${c}" stroke-width="112" stroke-linecap="round"/>
    <circle cx="672" cy="512" r="56" fill="${c}"/>`,
    tray: (c) => `
    <path d="M300 900V124H760" fill="none" stroke="${c}" stroke-width="170" stroke-linecap="round" stroke-linejoin="round"/>
    <path d="M300 512H500" fill="none" stroke="${c}" stroke-width="170" stroke-linecap="round"/>
    <circle cx="760" cy="512" r="88" fill="${c}"/>`,
  },
};

const svg = (body, size = 1024) =>
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${size} ${size}" width="${size}" height="${size}">${body}\n</svg>\n`;

const gradient = (id) => `
  <defs>
    <linearGradient id="${id}" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="${BG_FROM}"/>
      <stop offset="1" stop-color="${BG_TO}"/>
    </linearGradient>
  </defs>`;

/** 完整应用图标：圆角方底（四周留 64px 透明边）+ 白色图形。 */
const appIconBody = (key, id = "bg") => `${gradient(id)}
  <rect x="64" y="64" width="896" height="896" rx="208" fill="url(#${id})"/>${OPTIONS[key].glyph("#ffffff")}`;

/** 16/24px 专用简化版：底板铺满画布、图形用加粗的托盘版，避免细节糊成一团。 */
const smallIconBody = (key) => `${gradient("bg")}
  <rect x="16" y="16" width="992" height="992" rx="230" fill="url(#bg)"/>
  <g transform="translate(512 512) scale(0.78) translate(-512 -487)">${OPTIONS[key].tray("#ffffff")}
  </g>`;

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

/** Android 自适应图标前景：图形缩到 0.70，落在中央 66/108 安全区内。 */
const androidFg = (key, color = "#ffffff") => `
  <g transform="translate(512 512) scale(0.70) translate(-512 -512)">${OPTIONS[key].glyph(color)}
  </g>`;

/** Android 旧式圆形图标（API 25 及以下才会用到）。 */
const androidRound = (key) => `${gradient("bg")}
  <circle cx="512" cy="512" r="480" fill="url(#bg)"/>
  <g transform="translate(512 512) scale(0.80) translate(-512 -512)">${OPTIONS[key].glyph("#ffffff")}
  </g>`;

const androidBg = () => `${gradient("bg")}
  <rect width="1024" height="1024" fill="url(#bg)"/>`;

function writeSources(key) {
  const opt = OPTIONS[key];
  const src = join(here, "src");
  mkdirSync(src, { recursive: true });
  writeFileSync(join(src, "app-icon.svg"), svg(appIconBody(key)));
  writeFileSync(join(src, "android-fg.svg"), svg(androidFg(key)));
  writeFileSync(join(src, "android-bg.svg"), svg(androidBg()));
  writeFileSync(join(src, "android-monochrome.svg"), svg(androidFg(key)));
  writeFileSync(join(src, "android-legacy-round.svg"), svg(androidRound(key)));
  writeFileSync(join(src, "app-icon-small.svg"), svg(smallIconBody(key)));
  writeFileSync(join(src, "tray-light.svg"), svg(opt.tray("#ffffff")));
  writeFileSync(join(src, "tray-dark.svg"), svg(opt.tray("#1b1d22")));
  writeFileSync(
    join(src, "icon-manifest.json"),
    JSON.stringify(
      {
        default: "app-icon.svg",
        bg_color: BG_FLAT,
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
  mkdirSync(dir, { recursive: true });
  for (const [key, opt] of Object.entries(OPTIONS)) {
    writeFileSync(join(dir, `option-${key}-${opt.name}.svg`), svg(appIconBody(key)));
  }
}

/** 三个方案的对比图：每行一个方案，左半浅色背景、右半深色背景，各含 256/96/48/32/16 px。 */
function comparisonSheet() {
  const W = 1800;
  const rowH = 600;
  const sizes = [256, 96, 48, 32, 16];
  let body = `
  <rect width="${W}" height="${W}" fill="#f3f4f7"/>
  <rect x="${W / 2}" width="${W / 2}" height="${W}" fill="#101216"/>`;
  Object.keys(OPTIONS).forEach((key, row) => {
    for (const half of [0, 1]) {
      let x = half * (W / 2) + 90;
      const cy = row * rowH + rowH / 2;
      for (const s of sizes) {
        body += `
  <svg x="${x}" y="${cy - s / 2}" width="${s}" height="${s}" viewBox="0 0 1024 1024">${appIconBody(key, `g${key}${half}${s}`)}
  </svg>`;
        x += s + 60;
      }
    }
  });
  return svg(body, W);
}

/** 把真实渲染出的小尺寸 PNG 用最近邻放大排在一起，检查像素级清晰度。items: [{png, size}] */
function zoomSheet(rows) {
  const W = 1200;
  const cell = 256;
  const H = W;
  let body = `
  <rect width="${W}" height="${H}" fill="#f3f4f7"/>
  <rect x="${W / 2}" width="${W / 2}" height="${H}" fill="#101216"/>`;
  rows.forEach((row, r) => {
    row.forEach((png, i) => {
      const uri = "data:image/png;base64," + readFileSync(png).toString("base64");
      const y = 40 + r * (cell + 40);
      for (const half of [0, 1]) {
        const x = half * (W / 2) + 30 + i * (cell + 28);
        body += `
  <image x="${x}" y="${y}" width="${cell}" height="${cell}" image-rendering="optimizeSpeed" href="${uri}"/>`;
      }
    });
  });
  return svg(body, W);
}

function tauriIcon(args) {
  execFileSync("cargo", ["tauri", "icon", ...args], { cwd: desktop, stdio: "inherit" });
}

function renderPng(svgPath, size, outPng) {
  const tmp = join(here, ".tmp-render");
  rmSync(tmp, { recursive: true, force: true });
  tauriIcon([svgPath, "-p", String(size), "-o", tmp]);
  const produced = readdirSync(tmp).find((f) => f.endsWith(".png"));
  copyFileSync(join(tmp, produced), outPng);
  rmSync(tmp, { recursive: true, force: true });
}

const argv = process.argv.slice(2);
const key = argv.find((a) => a in OPTIONS) ?? "a";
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
  for (const [k, opt] of Object.entries(OPTIONS)) {
    renderPng(join(here, "options", `option-${k}-${opt.name}.svg`), 512, join(dir, `option-${k}-${opt.name}.png`));
  }
  // 小尺寸像素检查：每行一个方案，16px 与 32px 各放大到 256。
  const tmp = join(here, ".tmp-small");
  mkdirSync(tmp, { recursive: true });
  const rows = Object.entries(OPTIONS).map(([k, opt]) =>
    [16, 32].map((size) => {
      const out = join(tmp, `${k}-${size}.png`);
      renderPng(join(here, "options", `option-${k}-${opt.name}.svg`), size, out);
      return out;
    }),
  );
  const zoom = join(tmp, "zoom.svg");
  writeFileSync(zoom, zoomSheet(rows));
  renderPng(zoom, 1200, join(dir, "small-sizes-zoom.png"));
  rmSync(tmp, { recursive: true, force: true });
}

if (apply) {
  tauriIcon([join(src, "icon-manifest.json")]);
  // 托盘用单色小图标（目前 tray.rs 复用窗口图标，这些文件备用）。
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
