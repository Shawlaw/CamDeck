/**
 * C19 probe: measure the REAL running app's tile geometry over CDP.
 *
 * Connects to a WebView2 page that was launched with
 * WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9222 and reports, for every
 * tile: the grid class, each part's rect, whether the header content overflows its bar, and
 * whether the picture is bounded by the chrome. Read-only: it measures, it does not interact.
 *
 * Usage: node scripts/ui/c19_live_measure.mjs
 */

const ENDPOINT = process.env.C19_CDP || "http://127.0.0.1:9222";

class Session {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 1;
    this.pending = new Map();
    socket.addEventListener("message", (event) => {
      const message = JSON.parse(event.data);
      const waiter = this.pending.get(message.id);
      if (!waiter) return;
      this.pending.delete(message.id);
      if (message.error) waiter.reject(new Error(JSON.stringify(message.error)));
      else waiter.resolve(message.result);
    });
  }

  static async connect(url) {
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      socket.addEventListener("open", resolve, { once: true });
      socket.addEventListener("error", reject, { once: true });
    });
    return new Session(socket);
  }

  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.socket.send(JSON.stringify({ id, method, params }));
    });
  }

  async evaluate(expression) {
    const result = await this.send("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: true,
    });
    if (result.exceptionDetails) {
      throw new Error(JSON.stringify(result.exceptionDetails));
    }
    return result.result.value;
  }

  close() {
    this.socket.close();
  }
}

/** Collects everything we need from inside the page. */
const COLLECT = String.raw`
(() => {
  const round = (n) => Math.round(n * 100) / 100;
  const rect = (el) => {
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return { x: round(r.x), y: round(r.y), w: round(r.width), h: round(r.height),
             top: round(r.top), bottom: round(r.bottom), left: round(r.left), right: round(r.right) };
  };
  const grid = document.querySelector("[data-testid='camera-grid'], .grid, .camera-grid");
  const gridEl = grid || document.querySelector("main") || document.body;

  const tiles = Array.from(document.querySelectorAll(".tile")).map((tile, index) => {
    const head = tile.querySelector(".tile__head");
    const foot = tile.querySelector(".tile__foot");
    const stage = tile.querySelector(".tile__stage");
    const video = tile.querySelector(".tile__video");
    const stageStyle = stage ? getComputedStyle(stage) : null;
    const headStyle = head ? getComputedStyle(head) : null;

    // Does the header's content overflow the bar it lives in?
    let headOverflow = null;
    if (head) {
      const children = Array.from(head.children).map((child) => {
        const r = child.getBoundingClientRect();
        return {
          cls: String(child.className || child.tagName).slice(0, 40),
          text: (child.textContent || "").trim().slice(0, 24),
          left: round(r.left), right: round(r.right), w: round(r.width), h: round(r.height),
        };
      });
      const headRect = head.getBoundingClientRect();
      headOverflow = {
        scrollWidth: head.scrollWidth,
        clientWidth: head.clientWidth,
        overflowing: head.scrollWidth > head.clientWidth + 1,
        clipped: round(headRect.height) < round(Math.max(...children.map((c) => c.h), 0)),
        children,
      };
    }

    const tail = tile.querySelector("[data-testid^='state-chip']");
    const actions = tile.querySelector(".tile__actions");

    return {
      index,
      classes: String(tile.className),
      tile: rect(tile),
      head: rect(head),
      foot: rect(foot),
      stage: rect(stage),
      video: rect(video),
      stagePosition: stageStyle ? stageStyle.position : null,
      stageFlex: stageStyle ? stageStyle.flex : null,
      headStyle: headStyle ? { position: headStyle.position, background: headStyle.backgroundColor } : null,
      stateChip: tail ? { text: (tail.textContent || "").trim().slice(0, 32), rect: rect(tail) } : null,
      actionCount: actions ? actions.querySelectorAll("button").length : 0,
      headOverflow,
    };
  });

  const gridStyle = getComputedStyle(gridEl);
  return {
    url: location.href,
    gridClasses: String(gridEl.className),
    gridTemplateColumns: gridStyle.gridTemplateColumns,
    gridTemplateRows: gridStyle.gridTemplateRows,
    viewport: { w: window.innerWidth, h: window.innerHeight, dpr: window.devicePixelRatio },
    tileCount: tiles.length,
    tiles,
    layoutStore: (() => {
      try {
        const raw = window.__CAMDECK_STORE__;
        if (!raw) return null;
        return JSON.stringify(raw).slice(0, 200);
      } catch (error) {
        return "unreadable: " + String(error);
      }
    })(),
  };
})()
`;

async function main() {
  const list = await (await fetch(`${ENDPOINT}/json/list`)).json();
  const target = list.find((entry) => entry.type === "page");
  if (!target) throw new Error("no page target on the CDP endpoint");
  const session = await Session.connect(target.webSocketDebuggerUrl);
  try {
    const snapshot = await session.evaluate(COLLECT);
    console.log(JSON.stringify(snapshot, null, 2));
  } finally {
    session.close();
  }
}

main().catch((error) => {
  console.error("c19 probe failed:", error.message);
  process.exit(1);
});
