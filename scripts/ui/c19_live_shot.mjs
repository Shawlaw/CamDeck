/**
 * C19 evidence: capture the live app's current view over CDP.
 *
 * Usage: node scripts/ui/c19_live_shot.mjs <out.png>
 */

import { writeFileSync } from "node:fs";

const ENDPOINT = process.env.C19_CDP || "http://127.0.0.1:9222";
const out = process.argv[2] || "c19-live.png";

const list = await (await fetch(`${ENDPOINT}/json/list`)).json();
const target = list.find((entry) => entry.type === "page");
if (!target) throw new Error("no page target on the CDP endpoint");

const socket = new WebSocket(target.webSocketDebuggerUrl);
const pending = new Map();
let nextId = 1;

socket.addEventListener("message", (event) => {
  const message = JSON.parse(event.data);
  const waiter = pending.get(message.id);
  if (!waiter) return;
  pending.delete(message.id);
  if (message.error) waiter.reject(new Error(JSON.stringify(message.error)));
  else waiter.resolve(message.result);
});

await new Promise((resolve, reject) => {
  socket.addEventListener("open", resolve, { once: true });
  socket.addEventListener("error", reject, { once: true });
});

const send = (method, params = {}) =>
  new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    socket.send(JSON.stringify({ id, method, params }));
  });

const shot = await send("Page.captureScreenshot", { format: "png" });
writeFileSync(out, Buffer.from(shot.data, "base64"));
console.log(`wrote ${out}`);
socket.close();
