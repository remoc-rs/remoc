// The user interface of the whiteboard.
//
// Everything concerning the connection happens in the Rust code, which calls the
// methods of `ui` below.

const COLORS = ["#e0218a", "#1f8fff", "#1fa34a", "#f08a00", "#8b5cf6", "#00a3a3", "#d63a2f", "#8a7a5c"];

const root = document.getElementById("whiteboard");
root.innerHTML = `
    <div class="wb-main">
        <div class="wb-board">
            <canvas aria-label="Shared whiteboard"></canvas>
            <div class="wb-cover">
                <p data-id="message"></p>
                <button type="button" class="wb-primary" data-id="start"></button>
                <p class="wb-notice" data-id="notice">
                    By clicking “<span data-id="action"></span>” you agree that your data, including your
                    IP address, is sent through servers operated by
                    <a href="https://www.iroh.computer/legal" target="_blank" rel="noopener">number 0, Inc.</a>
                    The content of a whiteboard comes from its participants, and we are not responsible for it.
                    <a data-id="privacy" target="_blank">Privacy information</a>
                </p>
            </div>
        </div>
        <div class="wb-bar" hidden>
            <p class="wb-status" role="status"><span class="wb-swatch"></span><span data-id="status"></span></p>
            <button type="button" data-id="wave">👋 Wave</button>
            <button type="button" data-id="clear">Clear</button>
        </div>
    </div>
    <div class="wb-side">
        <div class="wb-invite" hidden>
            <svg role="img" aria-label="QR code of the link"><path fill="#000"/></svg>
            <p>Scan the code with your phone or open the link in another browser.
                Anyone who has the link can join while this tab is open, for up to one hour.</p>
            <button type="button" data-id="copy">Copy link</button>
            <p data-id="local" hidden>The address of this page is only valid on this computer.</p>
        </div>
        <div class="wb-panel"><strong>Remote calls</strong><ul data-id="calls"></ul></div>
        <div class="wb-panel"><strong>Values sent over channels</strong><ul data-id="channels"></ul></div>
    </div>`;

const find = (selector) => root.querySelector(selector);
const byId = (id) => find(`[data-id="${id}"]`);
const area = find(".wb-board");
const canvas = find("canvas");
const context = canvas.getContext("2d");

// The page can specify a link to its privacy information.
byId("privacy").hidden = !root.dataset.privacy;
byId("privacy").href = root.dataset.privacy ?? "";

const PREFIX = "#board=";
const address = location.hash.startsWith(PREFIX) ? decodeURIComponent(location.hash.slice(PREFIX.length)) : null;
// Allows for using another relay server, for example while developing.
const relay = new URLSearchParams(location.search).get("relay") ?? undefined;

let board = null;
let lines = [];
const cursors = new Map();

// --- Drawing -----------------------------------------------------------------

function drawLine({ color, x0, y0, x1, y1 }) {
    context.strokeStyle = COLORS[color];
    context.lineWidth = canvas.width / 260;
    context.lineCap = "round";
    context.beginPath();
    context.moveTo(x0 * canvas.width, y0 * canvas.height);
    context.lineTo(x1 * canvas.width, y1 * canvas.height);
    context.stroke();
}

new ResizeObserver(() => {
    canvas.width = Math.round(area.clientWidth * devicePixelRatio);
    canvas.height = Math.round(area.clientHeight * devicePixelRatio);
    lines.forEach(drawLine);
}).observe(area);

function position(event) {
    const rect = canvas.getBoundingClientRect();
    const limit = (value) => Math.min(Math.max(value, 0), 1);
    return [limit((event.clientX - rect.left) / rect.width), limit((event.clientY - rect.top) / rect.height)];
}

let last = null;
let cursorSent = 0;

canvas.addEventListener("pointerdown", (event) => {
    if (!board || event.button !== 0) return;
    canvas.setPointerCapture(event.pointerId);
    last = position(event);
    stroke(last); // a dot
});

canvas.addEventListener("pointermove", (event) => {
    if (!board) return;
    const here = position(event);
    if (event.timeStamp - cursorSent > 40) {
        cursorSent = event.timeStamp;
        board.moveCursor(...here);
        count("cursor", true);
    }
    if (last && Math.hypot(here[0] - last[0], here[1] - last[1]) > 0.003) stroke(here);
});

for (const type of ["pointerup", "pointercancel"]) {
    canvas.addEventListener(type, () => { last = null; });
}

canvas.addEventListener("pointerleave", () => board?.hideCursor());

function stroke(to) {
    const [x0, y0] = last;
    const [x1, y1] = to;
    last = to;
    // Show the line at once. It is remembered when it comes back from the board.
    drawLine({ color: board.color, x0, y0, x1, y1 });
    board.draw(x0, y0, x1, y1);
    count("pen", true);
}

// --- Calls and channels ------------------------------------------------------

const channels = new Map();

function entry(sent, name, total) {
    const item = document.createElement("li");
    const direction = document.createElement("span");
    direction.className = sent ? "wb-sent" : "wb-received";
    direction.textContent = sent ? "→" : "←";
    direction.title = sent ? "sent" : "received";
    const label = document.createElement("span");
    label.textContent = name;
    const number = document.createElement("span");
    number.textContent = total;
    item.append(direction, label, number);
    return { item, number, total: 1 };
}

function count(name, sent) {
    const channel = channels.get(name);
    if (channel) {
        channel.number.textContent = ++channel.total;
    } else {
        const added = entry(sent, name, 1);
        channels.set(name, added);
        byId("channels").append(added.item);
    }
}

// --- Called from Rust --------------------------------------------------------

const ui = {
    line(color, x0, y0, x1, y1) {
        const line = { color, x0, y0, x1, y1 };
        lines.push(line);
        drawLine(line);
        count("lines", false);
    },

    clear() {
        lines = [];
        context.clearRect(0, 0, canvas.width, canvas.height);
    },

    cursor(color, x, y) {
        count("cursors", false);
        if (color === board?.color) return;
        let dot = cursors.get(color);
        if (x === undefined) {
            dot?.remove();
            cursors.delete(color);
            return;
        }
        if (!dot) {
            dot = document.createElement("div");
            dot.className = "wb-cursor";
            dot.style.color = COLORS[color];
            cursors.set(color, dot);
            area.append(dot);
        }
        dot.style.left = `${x * 100}%`;
        dot.style.top = `${y * 100}%`;
    },

    waved(color) {
        const wave = document.createElement("div");
        wave.className = "wb-wave";
        wave.textContent = "👋";
        wave.style.background = COLORS[color];
        wave.style.left = `${8 + color * 11}%`;
        wave.addEventListener("animationend", () => wave.remove());
        area.append(wave);
    },

    call(received, call) {
        const list = byId("calls");
        list.prepend(entry(!received, call, received ? "received" : "called").item);
        while (list.children.length > 20) list.lastChild.remove();
    },

    expired() {
        end("This whiteboard was closed, since the time limit of one hour has been reached.");
    },

    disconnected() {
        // The connection is also closed after the time limit has been reached.
        if (board) end("The browser serving this whiteboard has gone.");
    },
};

function end(message) {
    board = null;
    cursors.forEach((dot) => dot.remove());
    cursors.clear();
    find(".wb-bar").hidden = true;
    find(".wb-invite").hidden = true;
    cover(message, "Start a new whiteboard");
}

// --- Starting and joining ----------------------------------------------------

// Nothing is loaded and no connection is made before the button has been clicked.
function cover(message, button) {
    find(".wb-cover").hidden = false;
    byId("message").textContent = message;
    byId("start").hidden = byId("notice").hidden = !button;
    if (button) byId("start").textContent = byId("action").textContent = button;
}

async function open(address) {
    cover(address ? "Joining the whiteboard …" : "Starting the whiteboard …");
    try {
        const wasm = await import("./whiteboard_wasm.js");
        await wasm.default();
        board = address
            ? await wasm.Whiteboard.join(ui, address, relay)
            : await wasm.Whiteboard.host(ui, relay);
        show(wasm, !address);
    } catch (error) {
        console.error(error);
        cover(`This did not work: ${error.message ?? error}.`, address ? "Start a new whiteboard" : "Try again");
    }
}

function show(wasm, hosting) {
    find(".wb-cover").hidden = true;
    find(".wb-bar").hidden = false;
    find(".wb-swatch").style.background = COLORS[board.color];
    byId("status").textContent = hosting
        ? "This browser tab is the server."
        : "Connected to the browser that started this whiteboard.";

    if (hosting) {
        const link = new URL(location.href);
        link.hash = PREFIX + board.address;
        const [size, path] = wasm.qrCode(link.href);
        find(".wb-invite").hidden = false;
        find(".wb-invite svg").setAttribute("viewBox", `-3 -3 ${size + 6} ${size + 6}`);
        find(".wb-invite path").setAttribute("d", path);
        byId("copy").onclick = async () => {
            await navigator.clipboard.writeText(link.href);
            byId("copy").textContent = "Copied";
            setTimeout(() => { byId("copy").textContent = "Copy link"; }, 1500);
        };
        byId("local").hidden = !["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
    }
}

let invited = address !== null;
byId("start").onclick = () => {
    if (invited) {
        invited = false;
        open(address);
        return;
    }

    // Forget the whiteboard of the link.
    history.replaceState(null, "", location.pathname + location.search);
    lines = [];
    context.clearRect(0, 0, canvas.width, canvas.height);
    open(null);
};
byId("wave").onclick = () => board?.wave();
byId("clear").onclick = () => board?.clear();

// Tell the others at once when this page is closed.
addEventListener("pagehide", () => board?.close());
addEventListener("pageshow", (event) => { if (event.persisted) location.reload(); });
addEventListener("hashchange", () => { if (location.hash.startsWith(PREFIX)) location.reload(); });

cover(invited ? "You have been invited to a shared whiteboard." : "",
    invited ? "Join the whiteboard" : "Start a whiteboard");
