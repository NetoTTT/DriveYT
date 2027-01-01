"use strict";
/* Set your repository here. On owner.github.io/repo it is detected automatically. */
const REPO_FALLBACK = "https://github.com/NetoTTT/DriveYT";
const REPO = (() => {
  const m = location.hostname.match(/^([^.]+)\.github\.io$/);
  const name = location.pathname.split("/")[1];
  return m && name && !name.includes(".") ? `https://github.com/${m[1]}/${name}` : REPO_FALLBACK;
})();

const $ = s => document.querySelector(s);
const el = (tag, props = {}, ...kids) => {
  const n = Object.assign(document.createElement(tag), props);
  n.append(...kids);
  return n;
};
document.querySelectorAll("[data-repo]").forEach(a => a.href = REPO);

/* ---------- Sample data used when a fetch fails ---------- */
const SAMPLE_VERSION = {
  version: "0.4.0", date: "2027-01-18", notes_url: REPO + "/releases",
  assets: [
    {os:"windows", arch:"x86_64", url:"DriveYT-0.4.0-setup-x86_64.exe", size:18874368, sha256:"sample-checksum-not-for-verification"},
    {os:"linux", arch:"x86_64", url:"DriveYT-0.4.0-x86_64.AppImage", size:24117248, sha256:"sample-checksum-not-for-verification"},
    {os:"linux", arch:"aarch64", url:"DriveYT-0.4.0-aarch64.AppImage", size:23068672, sha256:"sample-checksum-not-for-verification"}
  ]
};
const SAMPLE_CHANGELOG = [
  {version:"0.4.0", date:"2027-01-18", sections:{
    Added:["Mirror any folder to a playlist","Grace period setting for local file cleanup"],
    Changed:["Faster pagination on channels with thousands of videos"],
    Fixed:["Queue no longer stalls when the browser window is minimized"]}},
  {version:"0.3.0", date:"2026-11-02", sections:{
    Added:["Folders for channel videos, with drag and drop","Thumbnail picker in the editor"],
    Changed:["Upload queue is now saved after every state change"],
    Fixed:["Crash recovery no longer re-adds confirmed uploads"]}},
  {version:"0.2.0", date:"2026-08-21", sections:{
    Added:["Batch upload queue","Linux AppImage builds"], Changed:[],
    Fixed:["Long titles are validated before upload starts"]}}
];
const avatar = (letter, color) => "data:image/svg+xml," + encodeURIComponent(
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><rect width="100" height="100" fill="${color}"/><circle cx="50" cy="40" r="19" fill="#fff6e3"/><path d="M14 100c0-48 72-48 72 0z" fill="#fff6e3"/><text x="50" y="94" font-family="sans-serif" font-size="22" font-weight="bold" text-anchor="middle" fill="${color}">${letter}</text></svg>`);
const SAMPLE_PEOPLE = [
  ["sample-maintainer","Maintainer","#e8412c"],["sample-rustacean","Core developer","#2743d6"],
  ["sample-designer","UI and Slint","#c9399c"],["sample-tester","Linux packaging","#a47d0c"]
].map(([login, role, c]) => ({login, role, url: REPO, avatar: avatar(login[7].toUpperCase(), c)}));

async function load(file, isValid, sample) {
  try {
    const res = await fetch(file, {cache:"no-cache"});
    if (!res.ok) throw new Error(res.status);
    const data = await res.json();
    if (!isValid(data)) throw new Error("unexpected shape");
    return {data, sample:false};
  } catch (err) {
    console.info(`Using sample data for ${file}:`, err.message);
    return {data:sample, sample:true};
  }
}
/* Only allow web links coming from JSON */
const safeUrl = (u, fallback = REPO) => {
  try { const x = new URL(u, location.href); return ["http:","https:","file:"].includes(x.protocol) ? x.href : fallback; }
  catch { return fallback; }
};
const fmtDate = d => {
  const x = new Date(d + "T00:00:00Z");
  return isNaN(x) ? String(d || "") : x.toLocaleDateString("en-US", {year:"numeric", month:"short", day:"numeric", timeZone:"UTC"});
};

/* ---------- Download ---------- */
const normArch = a => /arm64|aarch64/i.test(a) ? "aarch64" : /x86_64|x64|amd64/i.test(a) ? "x86_64" : String(a);
async function detectPlatform() {
  const ua = navigator.userAgent;
  let os = /Android|iPhone|iPad|iPod/i.test(ua) ? "mobile" : /Windows/i.test(ua) ? "windows" : /Mac/i.test(ua) ? "mac" : /Linux|X11/i.test(ua) ? "linux" : "unknown";
  let arch = /aarch64|arm64/i.test(ua) ? "aarch64" : "x86_64";
  try {
    const h = await navigator.userAgentData?.getHighEntropyValues(["architecture"]);
    if (h?.architecture === "arm") arch = "aarch64";
  } catch {}
  return {os, arch};
}
function kind(url) {
  const m = String(url).match(/\.(exe|msi|zip|appimage|deb|rpm|tar\.gz|tar\.xz|flatpak)(?:$|\?)/i);
  return m ? m[1].toLowerCase().replace("appimage","AppImage") : "package";
}
const osName = o => ({windows:"Windows", linux:"Linux"}[o] || o);

async function renderDownloads() {
  const [{data:v, sample}, me] = await Promise.all([
    load("./version.json", d => d && typeof d.version === "string" && Array.isArray(d.assets) && d.assets.length, SAMPLE_VERSION),
    detectPlatform()
  ]);
  const list = v.assets.map(a => ({...a, os:String(a.os).toLowerCase(), arch:normArch(a.arch)}));
  // Exact arch first. Windows on ARM can run x86_64 builds, Linux cannot be assumed to.
  const best = list.find(a => a.os === me.os && a.arch === me.arch)
    || (me.os === "windows" ? list.find(a => a.os === "windows" && a.arch === "x86_64") : undefined);
  const href = a => sample ? REPO + "/releases" : safeUrl(a.url);

  $("#sampleVersion").hidden = !sample;
  $("#heroVersion").textContent = `v${v.version}${sample ? " (sample)" : ""}`;
  const info = $("#relInfo");
  info.replaceChildren(`v${v.version} · ${fmtDate(v.date)} · `,
    el("a", {href: sample ? REPO + "/releases" : safeUrl(v.notes_url), textContent:"Release notes"}));

  list.sort((a, b) => (b === best) - (a === best));
  $("#assets").replaceChildren(...list.map(a => {
    const size = Number(a.size) > 0 ? ` · ${(a.size / 1048576).toFixed(0)} MB` : "";
    return el("article", {className:"asset" + (a === best ? " match" : "")},
      el("h3", {textContent:osName(a.os)}),
      el("p", {className:"mono", textContent:`${a.arch === "aarch64" ? "ARM64" : "x64"} · ${kind(a.url)}${size}`}),
      el("a", {className:"btn" + (a === best ? " red" : ""), href:href(a), textContent:"Download"}));
  }));

  const pick = os => {
    const a = list.find(x => x.os === os && x.arch === me.arch) || list.find(x => x.os === os);
    document.querySelectorAll(".hero .os button").forEach(b => b.classList.toggle("on", b.dataset.os === os));
    $("#heroLabel").textContent = `Download for ${osName(os)}`;
    $("#heroDownload").href = a ? href(a) : REPO + "/releases";
  };
  document.querySelectorAll(".hero .os button").forEach(b => {
    b.disabled = !list.some(x => x.os === b.dataset.os);
    b.onclick = () => pick(b.dataset.os);
  });
  pick(best ? best.os : (list.some(x => x.os === me.os) ? me.os : "windows"));
}

/* ---------- Changelog ---------- */
async function renderChangelog() {
  const {data, sample} = await load("./changelog.json", d => Array.isArray(d) && d.length && d.every(r => r && r.version), SAMPLE_CHANGELOG);
  $("#sampleLog").hidden = !sample;
  const entry = r => el("li", {className:"rel"},
    el("div", {}, el("h3", {textContent:"v" + r.version}), el("time", {className:"mono", dateTime:r.date || "", textContent:fmtDate(r.date)})),
    el("div", {className:"sections"}, ...["Added","Changed","Fixed"].filter(k => r.sections?.[k]?.length).map(k =>
      el("div", {className:"sec"},
        el("span", {className:"chip " + k, textContent:k}),
        el("ul", {}, ...r.sections[k].map(t => el("li", {textContent:t})))))));
  $("#timeline").replaceChildren(...data.map(entry));
}

/* ---------- Contributors ---------- */
async function renderPeople() {
  const {data, sample} = await load("./contributors.json", d => Array.isArray(d) && d.length && d.every(p => p && p.login), SAMPLE_PEOPLE);
  $("#samplePeople").hidden = !sample;
  const MAX = 18;
  $("#people").replaceChildren(...data.slice(0, MAX).map(p => {
    const src = String(p.avatar || "");
    const img = el("img", {alt:"", loading:"lazy", width:200, height:200,
      src: src.startsWith("data:image/") ? src : safeUrl(src || "missing", "")});
    img.onerror = () => { img.onerror = null; img.src = avatar(String(p.login)[0].toUpperCase(), "#2743d6"); };
    return el("li", {className:"person"},
      el("a", {href:safeUrl(p.url)}, img, el("strong", {textContent:p.login}), el("span", {className:"mono", textContent:p.role || "Contributor"})));
  }));
  if (data.length > MAX) $("#people").append(el("li", {className:"person more"},
    el("a", {href:REPO + "/graphs/contributors"}, el("strong", {textContent:`+${data.length - MAX}`}), el("span", {className:"mono", textContent:"more on GitHub"}))));
}


document.querySelectorAll(".drawer .tab").forEach(t => t.onclick = () => {
  const m = t.closest(".drawer").previousElementSibling;
  if (m?.classList.contains("mark")) m.scrollIntoView({behavior:"smooth"});
});
const fit = () => document.querySelectorAll(".drawer").forEach(d => {
  d.classList.remove("tall");
  if (matchMedia("(max-width:820px),(max-height:600px)").matches) return;
  const w = d.querySelector(".wrap");
  if (w.scrollHeight > d.clientHeight) d.classList.add("tall");
});
addEventListener("resize", fit);
document.querySelectorAll(".drawer details").forEach(x => x.addEventListener("toggle", fit));
Promise.allSettled([
  $("#heroDownload") && renderDownloads(),
  $("#timeline") && renderChangelog(),
  $("#people") && renderPeople()
]).then(() => {
  fit();
  // Re-align deep links once dynamic content has changed the page height.
  if (location.hash) document.getElementById(location.hash.slice(1))?.scrollIntoView({behavior:"instant"});
});
