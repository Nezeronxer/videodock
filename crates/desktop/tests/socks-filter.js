// Test-only SOCKS relay. Once the marker exists, deny new Wikidata connections.
const net = require("net");
const fs = require("fs");
const [port, marker, mode = "block-wikidata"] = process.argv.slice(2);
if (!port || !marker) throw new Error("Expected port and marker");
let fallback = false;

net.createServer(client => {
    let buffer = Buffer.alloc(0);
    let stage = "greeting";
    client.on("error", () => {});
    function receive(chunk) {
        buffer = Buffer.concat([buffer, chunk]);
        if (stage === "greeting") {
            if (buffer.length < 2 || buffer.length < 2 + buffer[1]) return;
            if (buffer[0] !== 5 || !buffer.subarray(2, 2 + buffer[1]).includes(0)) return client.destroy();
            buffer = buffer.subarray(2 + buffer[1]);
            client.write(Buffer.from([5, 0]));
            stage = "request";
        }
        if (stage !== "request" || buffer.length < 5) return;
        const type = buffer[3];
        const addressLength = type === 1 ? 4 : type === 4 ? 16 : type === 3 ? buffer[4] + 1 : 0;
        const length = 4 + addressLength + 2;
        if (!addressLength || buffer.length < length) return;
        if (buffer[0] !== 5 || buffer[1] !== 1) return client.destroy();
        const host = type === 3 ? buffer.subarray(5, 5 + buffer[4]).toString("ascii").toLowerCase() : "";
        const active = fs.existsSync(marker);
        const wikidata = host === "wikidata.org" || host.endsWith(".wikidata.org");
        const youtube = host === "youtube.com" || host.endsWith(".youtube.com") || host === "youtubei.googleapis.com";
        if (active && mode === "fallback" && wikidata && !fallback) {
            fallback = true;
            console.log("fallback-wikidata");
        }
        if (active && ((mode === "block-wikidata" && wikidata) || (mode === "fallback" && youtube && !fallback))) {
            if (mode === "fallback") console.log("blocked-youtube");
            client.end(Buffer.from([5, 2, 0, 1, 0, 0, 0, 0, 0, 0]));
            return;
        }
        stage = "connecting";
        client.pause();
        const request = buffer.subarray(0, length);
        const remaining = buffer.subarray(length);
        const upstream = net.connect(1080, "127.0.0.1");
        upstream.on("error", () => client.destroy());
        client.on("close", () => upstream.destroy());
        upstream.once("connect", () => upstream.write(Buffer.from([5, 1, 0])));
        upstream.once("data", greeting => {
            if (greeting.length !== 2 || greeting[0] !== 5 || greeting[1] !== 0) return client.destroy();
            upstream.write(request);
            if (remaining.length) upstream.write(remaining);
            client.removeListener("data", receive);
            upstream.pipe(client);
            client.pipe(upstream);
            client.resume();
        });
    }
    client.on("data", receive);
}).listen(Number(port), "127.0.0.1", () => console.log("ready"));
