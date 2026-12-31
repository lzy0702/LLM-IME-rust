import { Lim2Client } from "./lib/lim2-client.mjs";

const PIPE = process.env.LLM_IME_PIPE || "\\\\.\\pipe\\llm_ime";
const client = new Lim2Client();
await client.connect(PIPE);

try {
  const t0 = performance.now();
  const sess = await client.hello({ sessionId: "", warmup: true });
  const sid = sess.ok.sessionId;
  console.log(
    "hello:",
    +(performance.now() - t0).toFixed(1),
    "ms",
    JSON.stringify(sess.ok).slice(0, 80),
  );

  let gen = 1;
  for (const rawKeys of ["nihao", "women", "zhongguo"]) {
    const tk = performance.now();
    const r = await client.queryCandidates({
      sessionId: sid,
      generation: gen++,
      rawKeys,
      limit: 512,
    });
    const words = (r.ok.items || []).slice(0, 4).map((c) => c.word).join(",");
    console.log(
      `candidates ${rawKeys}: ${+(performance.now() - tk).toFixed(1)} ms -> ${words}`,
    );
  }

  const tc = performance.now();
  const com = await client.commit({
    sessionId: sid,
    text: "你好",
    isNew: true,
    update: true,
    learn: true,
  });
  console.log(
    "commit:",
    +(performance.now() - tc).toFixed(1),
    "ms",
    JSON.stringify(com.ok).slice(0, 80),
  );
} finally {
  client.close();
}
