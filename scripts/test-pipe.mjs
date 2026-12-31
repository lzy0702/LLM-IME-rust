import net from "node:net";

const PIPE = "\\\\.\\pipe\\llm_ime";

function call(payload) {
	return new Promise((resolve, reject) => {
		const t0 = performance.now();
		const sock = net.connect(PIPE);
		let buf = "";
		sock.on("connect", () => sock.write(JSON.stringify(payload) + "\n"));
		sock.on("data", (d) => {
			buf += d.toString("utf-8");
			const i = buf.indexOf("\n");
			if (i >= 0) {
				const ms = performance.now() - t0;
				sock.end();
				resolve({ ms: +ms.toFixed(1), resp: JSON.parse(buf.slice(0, i)) });
			}
		});
		sock.on("error", reject);
		setTimeout(() => { sock.destroy(); reject(new Error("timeout")); }, 5000);
	});
}

const sess = await call({ type: "session" });
console.log("session:", sess.ms, "ms", JSON.stringify(sess.resp).slice(0, 80));
const sid = sess.resp.sessionId;
for (const keys of ["nihao", "women", "zhongguo"]) {
	const r = await call({ type: "candidates", sessionId: sid, keys });
	const words = (r.resp.candidates || []).slice(0, 4).map((c) => c.word).join(",");
	console.log(`candidates ${keys}: ${r.ms} ms -> ${words}`);
}
const com = await call({ type: "commit", sessionId: sid, text: "你好", new: true });
console.log("commit:", com.ms, "ms", JSON.stringify(com.resp).slice(0, 60));
