// Drives the REAL tab menu (`Menu.switchTo`) against a private service, over HTTP:
//   BASE TOKEN FOLDER PASSWORD PROGRAM  node --import ../boot.mjs shp236_menu_switch.mjs
import * as herdr from "herdr";
import { Client } from "../../mods/lib/client.js";

const { BASE, TOKEN, FOLDER, PASSWORD, PROGRAM } = process.env;
herdr.reset();
herdr.putFile("/svc/service.json", JSON.stringify({ port: Number(new URL(BASE).port), id: "svc" }));
herdr.setSpaces?.([{ id: "sp1", folder: FOLDER, active: true }]);
herdr.setProps({ overlay: "ov-menu", tab: "tab", target: { id: "tb1" } });
const { default: Menu } = await import("../../mods/shprd-menu/main.js");
const menu = new Menu();
menu.init({}, { sleep: async () => {}, notify: () => {}, focus_handle: () => ({ focus() {} }), timer: { after: () => ({ cancel() {} }), every: () => ({ cancel() {} }) } });
const client = new Client({ base: BASE, dir: "/svc", record: { id: "svc" }, token: TOKEN, folder: FOLDER });
client.userKeyHeader = async () => ({ "x-shprd-password": PASSWORD });
const puts = [];
const real = client.putSetting.bind(client);
client.putSetting = (...a) => (puts.push({ key: a[0], value: a[1], forRepo: a[2], also: (a[3] ?? []).map((m) => m.key) }), real(...a));
menu.client = client;
menu.roster = await client.roster();
await menu.switchTo(PROGRAM);
console.log(JSON.stringify({ failure: menu.failure, notice: menu.notice, puts }));
