// Drives the desktop Settings planner (lib/settings.js) against a private service over HTTP:
// turn the switch off, then (same session, no reload: the reply of each write replaces the document)
// pick a reviewer of the worker's vendor. BASE TOKEN FOLDER PASSWORD.
import { crossVendorOn, reviewBlocks } from "../../mods/lib/settings.js";

const { BASE, TOKEN, FOLDER, PASSWORD } = process.env;
const h = { authorization: `Bearer ${TOKEN}`, "content-type": "application/json", "x-shprd": "1", "x-shprd-password": PASSWORD };
const q = `?repo=${encodeURIComponent(FOLDER)}`;
const get = async (p) => (await fetch(`${BASE}${p}${q}`, { headers: h })).json();
const put = async (key, value) => {
  const r = await fetch(`${BASE}/api/settings${q}`, { method: "PUT", headers: h, body: JSON.stringify({ key, value, for_repo: true }) });
  return { status: r.status, body: await r.json().catch(() => ({})) };
};
const roster = await get("/api/roster");
let failure = null;
let doc = (await put("roles.worker.agent", "claude")).body;
if (!doc.values) doc = await get("/api/settings");
const blockedOn = Object.keys(reviewBlocks(doc, roster, "reviewer", 0));
const off = await put("review.cross_vendor", false);
doc = off.body.values ? off.body : await get("/api/settings");
const blockedOff = Object.keys(reviewBlocks(doc, roster, "reviewer", 0));
if (crossVendorOn(doc)) failure = "switch still on";
const pick = await put("roles.reviewer.agent", "claude");
if (pick.status >= 300) failure = `reviewer write refused ${pick.status} ${JSON.stringify(pick.body)}`;
console.log(JSON.stringify({ blockedOn, blockedOff, failure }));
