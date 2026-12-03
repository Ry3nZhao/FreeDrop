import { readFileSync, writeFileSync, mkdirSync, readdirSync, copyFileSync, rmSync } from "node:fs";
import { execFileSync } from "node:child_process";
// 落地检查图：用 src-tauri 里实际生成的文件拼一张图。在 apps/desktop 下执行：
//   node design/icon/check-applied.mjs design/icon/previews/applied-check
const D = process.cwd(), T = D + "/src-tauri", RES = T + "/gen/android/app/src/main/res", OUT = process.argv[2];
const uri = (b) => "data:image/png;base64," + b.toString("base64");
const f = (p) => uri(readFileSync(p));
// icon.ico entries
const ico = readFileSync(T + "/icons/icon.ico"); const n = ico.readUInt16LE(4); const ent = [];
for (let i = 0; i < n; i++) { const o = 6 + 16 * i; const s = ico[o] || 256; const len = ico.readUInt32LE(o + 8), off = ico.readUInt32LE(o + 12); ent.push({ s, d: ico.subarray(off, off + len) }); }
ent.sort((a, b) => a.s - b.s);
const W = 1400; let b = `<rect width="${W}" height="${W}" fill="#FBFAF7"/><rect x="700" width="700" height="${W}" fill="#1f1f1f"/>`;
const img = (x, y, s, h, extra = "") => `<image x="${x}" y="${y}" width="${s}" height="${s}" href="${h}" ${extra}/>`;
const px = 'image-rendering="optimizeSpeed"';
let y = 40;
// row 1: Android adaptive: bg+fg composite under masks, + themed mono, legacy square/round
const bg = f(RES + "/mipmap-xxxhdpi/ic_launcher_background.png"), fg = f(RES + "/mipmap-xxxhdpi/ic_launcher_foreground.png"), mono = f(RES + "/mipmap-xxxhdpi/ic_launcher_monochrome.png");
let defs = "";
[["c", "circle"], ["q", "sq"], ["r", "rr"]].forEach(([id, k], i) => {
  for (const h of [0, 1]) {
    const x = h * 700 + 30 + i * 115, cid = id + h;
    // adaptive 108dp canvas, mask shows the central 72/108 ≈ 0.667 area. draw 162 then crop to 108 center
    const S = 108, big = S * 1.5, cx = x + S / 2, cy = y + S / 2;
    defs += k === "circle" ? `<clipPath id="${cid}"><circle cx="${cx}" cy="${cy}" r="${S / 2}"/></clipPath>` : `<clipPath id="${cid}"><rect x="${x}" y="${y}" width="${S}" height="${S}" rx="${k === "sq" ? S * 0.32 : S * 0.18}"/></clipPath>`;
    b += `<g clip-path="url(#${cid})">${img(cx - big / 2, cy - big / 2, big, bg)}${img(cx - big / 2, cy - big / 2, big, fg)}</g>`;
  }
});
for (const h of [0, 1]) {
  const x = h * 700 + 30 + 3 * 115, S = 108, big = 162, cx = x + 54, cy = y + 54;
  defs += `<clipPath id="t${h}"><circle cx="${cx}" cy="${cy}" r="54"/></clipPath><filter id="tint${h}"><feColorMatrix type="matrix" values="0 0 0 0 0.07  0 0 0 0 0.23  0 0 0 0 0.21  0 0 0 1 0"/></filter>`;
  b += `<g clip-path="url(#t${h})"><rect x="${x}" y="${y}" width="108" height="108" fill="#D7ECE8"/>${img(cx - 81, cy - 81, big, mono, `filter="url(#tint${h})"`)}</g>`;
  b += img(x + 120, y + 9, 90, f(RES + "/mipmap-xxxhdpi/ic_launcher.png")) + img(x + 222, y + 9, 90, f(RES + "/mipmap-xxxhdpi/ic_launcher_round.png"));
}
y += 170;
// row 2: ico layers, actual + zoomed
for (const h of [0, 1]) { let x = h * 700 + 30; for (const e of ent) { if (e.s > 64) continue; b += img(x, y + 64 - e.s / 2, e.s, uri(e.d)); x += e.s + 16; } }
y += 120;
for (const h of [0, 1]) { let x = h * 700 + 30; for (const e of ent.filter(e => e.s <= 32)) { b += img(x, y, 192, uri(e.d), px); x += 210; } }
y += 230;
// row 3: tray mono actual + zoom
for (const h of [0, 1]) { const t = h ? "light" : "dark"; let x = h * 700 + 30;
  for (const s of [16, 32]) { b += img(x, y + 40 - s / 2, s, f(`${T}/icons/tray/tray-${t}-${s}.png`)); x += s + 20; }
  for (const s of [16, 32]) { b += img(x, y - 30, 160, f(`${T}/icons/tray/tray-${t}-${s}.png`), px); x += 180; }
  b += img(x, y - 30, 160, f(`${T}/icons/32x32.png`), px);
}
y += 200;
// row 4: big icon.png & 128
for (const h of [0, 1]) { const x = h * 700 + 30; b += img(x, y, 256, f(T + "/icons/icon.png")) + img(x + 290, y + 64, 128, f(T + "/icons/128x128.png")) + img(x + 450, y + 96, 64, f(T + "/icons/64x64.png")) + img(x + 540, y + 112, 32, f(T + "/icons/32x32.png")); }
writeFileSync(OUT + ".svg", `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W} ${W}" width="${W}" height="${W}"><defs>${defs}</defs>${b}</svg>`);
const tmp = OUT + "-tmp"; rmSync(tmp, { recursive: true, force: true });
execFileSync("cargo", ["tauri", "icon", OUT + ".svg", "-p", String(W), "-o", tmp], { stdio: "ignore" });
copyFileSync(tmp + "/" + readdirSync(tmp).find(x => x.endsWith(".png")), OUT + ".png"); rmSync(tmp, { recursive: true, force: true }); rmSync(OUT + ".svg");
console.log(ent.map(e => e.s).join(","));
