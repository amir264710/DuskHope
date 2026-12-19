// Real-browser end-to-end test: two Chromium pages talk through a running DuskHope server
// (WebTransport + WebCodecs Opus + AudioWorklet), using Chromium's fake microphone.
// Usage: node e2e/browser.mjs <pageUrl> <spkiHashBase64>   (server must already be running)
import { chromium } from "playwright";

const [pageUrl, spki] = process.argv.slice(2);
const server = process.env.DH_SERVER ?? "127.0.0.1:7879";
const fail = (m) => { console.error("FAIL:", m); process.exitCode = 1; };
const until = async (fn, what, ms = 15000) => {
  const t = Date.now();
  while (Date.now() - t < ms) { if (await fn()) return; await new Promise((r) => setTimeout(r, 200)); }
  throw new Error("timeout waiting for " + what);
};

const browser = await chromium.launch({
  channel: process.env.DH_CHANNEL ?? "chrome",
  args: [
    "--use-fake-ui-for-media-stream",
    "--use-fake-device-for-media-stream",
    "--autoplay-policy=no-user-gesture-required",
    `--ignore-certificate-errors-spki-list=${spki}`,
    `--origin-to-force-quic-on=${server}`,
  ],
});
async function user(name) {
  const ctx = await browser.newContext({ permissions: ["microphone"] });
  const page = await ctx.newPage();
  page.on("console", (m) => { if (m.type() === "error") console.log(`[${name}]`, m.text()); });
  page.on("pageerror", (e) => console.log(`[${name}] pageerror`, e.message));
  await page.goto(pageUrl);
  const inputs = page.locator("form input");
  await inputs.nth(1).fill(server);
  await inputs.nth(2).fill(name);
  await page.locator("button.primary").click();
  await page.waitForSelector(".chans", { timeout: 15000 });
  return page;
}

try {
  const a = await user("alice");
  const b = await user("bob");
  // Presence: each sees the other in the Lobby.
  await until(async () => (await a.locator(".user", { hasText: "bob" }).count()) > 0, "alice sees bob");
  await until(async () => (await b.locator(".user", { hasText: "alice" }).count()) > 0, "bob sees alice");
  console.log("ok presence");

  // Chat
  await a.locator(".send input").fill("hello from alice");
  await a.locator(".send button").click();
  await until(async () => (await b.locator(".msg .txt", { hasText: "hello from alice" }).count()) > 0, "bob receives chat");
  console.log("ok chat");

  // Voice: fake mic tone opens the VAD; bob must receive AND decode Opus from alice.
  await a.locator(".controls select").selectOption("open");
  await until(async () => (await b.evaluate(() => window.__dh?.decoded ?? 0)) > 25, "bob decodes alice's voice");
  const st = await b.evaluate(() => window.__dh);
  console.log("ok voice", JSON.stringify(st));
  await until(async () => (await b.locator(".user.speaking", { hasText: "alice" }).count()) > 0, "speaking indicator");
  console.log("ok speaking indicator");

  // Channel move: bob moves to #General; alice no longer reaches him.
  await b.locator(".chan", { hasText: "General" }).click();
  await until(async () => (await b.locator(".chan.cur", { hasText: "General" }).count()) > 0, "bob in General");
  const before = await b.evaluate(() => window.__dh.received);
  await new Promise((r) => setTimeout(r, 1500));
  const after = await b.evaluate(() => window.__dh.received);
  if (after - before > 3) fail(`bob still receives voice in another channel (${after - before} frames)`);
  else console.log("ok channel isolation");
} catch (e) {
  fail(e.message);
} finally {
  await browser.close();
}
