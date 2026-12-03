// Test-only mock upstream for local `wrangler dev` runs. Not deployed: the
// Worker itself is pure Rust (../src/lib.rs).
import http from "node:http";

const port = Number(process.env.MOCK_PORT || 9099);

const server = http.createServer((req, res) => {
	let body = "";
	req.on("data", (chunk) => {
		body += chunk;
	});
	req.on("end", () => {
		if (req.url !== "/v1/chat/completions" || req.method !== "POST") {
			res.writeHead(404, { "content-type": "application/json" });
			res.end(JSON.stringify({ error: "not found" }));
			return;
		}
		if (req.headers.authorization !== "Bearer upstream-key") {
			res.writeHead(401, { "content-type": "application/json" });
			res.end(JSON.stringify({ error: "bad upstream key" }));
			return;
		}
		const payload = JSON.parse(body || "{}");
		if (payload.stream) {
			res.writeHead(200, { "content-type": "text/event-stream" });
			res.write(`data: ${JSON.stringify({ choices: [{ delta: { content: "hel" } }] })}\n\n`);
			res.write(`data: ${JSON.stringify({ choices: [{ delta: { content: "lo" } }] })}\n\n`);
			res.end("data: [DONE]\n\n");
			return;
		}
		res.writeHead(200, { "content-type": "application/json" });
		res.end(
			JSON.stringify({
				id: "chatcmpl-mock",
				object: "chat.completion",
				model: payload.model,
				choices: [{ index: 0, message: { role: "assistant", content: "hello" } }],
			}),
		);
	});
});

server.listen(port, "127.0.0.1", () => {
	console.log(`mock upstream on http://127.0.0.1:${port}`);
});