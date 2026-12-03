// Local end-to-end verification against the real Rust backend + the Next dev
// server. Every check prints PASS/FAIL and the script exits non-zero on fail.
// Screenshots land in e2e/screenshots/ and are checked on disk before exit.
import { chromium } from "@playwright/test";
import fs from "node:fs";
import path from "node:path";

const WEB = process.env.VERIFY_BASE ?? "http://127.0.0.1:3001";
const OUTBOX = process.env.VERIFY_OUTBOX;
const SHOTS = "e2e/screenshots";
fs.mkdirSync(SHOTS, { recursive: true });

let pass = 0;
const fails = [];
function check(name, ok, detail = "") {
  if (ok) {
    pass++;
    console.log(`PASS ${name}${detail ? " :: " + detail : ""}`);
  } else {
    fails.push(name);
    console.log(`FAIL ${name}${detail ? " :: " + detail : ""}`);
  }
}

function codeFor(email) {
  const lines = fs.readFileSync(OUTBOX, "utf8").trim().split("\n").map((l) => l.toLowerCase());
  const want = `to=${email.toLowerCase()}`;
  for (let i = lines.length - 1; i >= 0; i--) {
    if (lines[i].includes(want)) {
      const m = /code=(\d+)/.exec(lines[i]);
      if (m) return m[1];
    }
  }
  return null;
}

async function api(cookie, method, url, body) {
  const res = await fetch(`${WEB}${url}`, {
    method,
    headers: {
      "content-type": "application/json",
      ...(cookie ? { cookie } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
  });
  let json = null;
  const text = await res.text();
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = { raw: text };
  }
  const set = res.headers.get("set-cookie");
  return { status: res.status, json, cookie: set ? set.split(";")[0] : null };
}

/** Fresh workspace: sign up, then verify with the code the dev sink wrote. */
async function newTenant(tag) {
  const email = `${tag}-${Date.now()}-${Math.floor(Math.random() * 1e4)}@brandbuild.test`;
  const password = "Str0ngPassw0rd!23";
  const signup = await api(null, "POST", "/v1/auth/signup", { name: tag, identifier: email, password });
  if (signup.status !== 201) throw new Error(`signup ${signup.status} ${JSON.stringify(signup.json)}`);
  const code = codeFor(email);
  if (!code) throw new Error("no code in dev mail sink for " + email);
  const verify = await api(null, "POST", "/v1/auth/code/verify", { identifier: email, code });
  if (verify.status !== 200 || !verify.cookie) throw new Error(`verify ${verify.status}`);
  return { email, password, cookie: verify.cookie };
}

const browser = await chromium.launch();
const page = await browser.newPage({ viewport: { width: 1440, height: 1100 } });

// ---------- 1. auth ----------
const a = await newTenant("flowA");
check("signup -> verify sets session cookie", !!a.cookie);

const noAuth = await api(null, "GET", "/v1/web/session");
check("session without cookie is 401", noAuth.status === 401, `got ${noAuth.status}`);

const sess = await api(a.cookie, "GET", "/v1/web/session");
check("session with cookie is 200", sess.status === 200, `got ${sess.status}`);

// ---------- 2. drafts: create / edit / read back ----------
const created = await api(a.cookie, "POST", "/v1/web/drafts", {
  title: "Tenant A draft",
  body: "first caption",
  platforms: ["ig"],
});
check("create draft 200/201", created.status === 200 || created.status === 201, `got ${created.status}`);
const draftId = created.json?.id ?? created.json?.data?.id;
check("create draft returns an id", !!draftId, String(draftId));

const patched = await api(a.cookie, "PATCH", `/v1/web/drafts/${draftId}`, { body: "edited caption" });
check("patch draft 200", patched.status === 200, `got ${patched.status}`);

const one = await api(a.cookie, "GET", `/v1/web/drafts/${draftId}`);
check("get draft by id 200", one.status === 200, `got ${one.status}`);
const oneBody = one.json?.body ?? one.json?.data?.body;
check("edited body persisted", oneBody === "edited caption", String(oneBody));

const list = await api(a.cookie, "GET", "/v1/web/drafts");
const listIds = (Array.isArray(list.json) ? list.json : list.json?.data ?? []).map((d) => d.id);
check("draft appears in list", listIds.includes(draftId), `${listIds.length} drafts`);

// ---------- 3. approvals: send, list, approve ----------
const forReview = await api(a.cookie, "POST", "/v1/web/posts", {
  title: "Needs review",
  caption: "approval caption",
  platforms: ["ig"],
  intent: "approval",
  scheduledAt: new Date(Date.now() + 6 * 3600_000).toISOString(),
});
check("create post for approval", forReview.status === 200 || forReview.status === 201, `got ${forReview.status}`);
const postId = forReview.json?.id ?? forReview.json?.data?.id;

const approvals = await api(a.cookie, "GET", "/v1/web/approvals");
const pending = (Array.isArray(approvals.json) ? approvals.json : approvals.json?.data ?? []).map((p) => p.id);
check("post is waiting for approval", pending.includes(postId), `${pending.length} pending`);

const approved = await api(a.cookie, "POST", `/v1/web/posts/${postId}/approve`);
check("approve post 200", approved.status === 200, `got ${approved.status}`);
const reload = await api(a.cookie, "GET", "/v1/web/approvals");
const rows = Array.isArray(reload.json) ? reload.json : reload.json?.data ?? [];
const mine = rows.find((p) => p.id === postId);
check("approved post no longer waits for a decision", !mine || mine.state !== "in_review", JSON.stringify(mine?.state));

const doubleApprove = await api(a.cookie, "POST", `/v1/web/posts/${postId}/approve`);
check("approving twice is 409", doubleApprove.status === 409, `got ${doubleApprove.status}`);

// ---------- 4. tenant isolation ----------
const b = await newTenant("flowB");
const crossDraft = await api(b.cookie, "GET", `/v1/web/drafts/${draftId}`);
check("tenant B cannot read tenant A draft", crossDraft.status === 404, `got ${crossDraft.status}`);
const crossPatch = await api(b.cookie, "PATCH", `/v1/web/drafts/${draftId}`, { body: "hijack" });
check("tenant B cannot patch tenant A draft", crossPatch.status === 404, `got ${crossPatch.status}`);
const crossApprove = await api(b.cookie, "POST", `/v1/web/posts/${postId}/approve`);
check("tenant B cannot decide tenant A post", crossApprove.status === 404 || crossApprove.status === 409, `got ${crossApprove.status}`);
const bDrafts = await api(b.cookie, "GET", "/v1/web/drafts");
const bIds = (Array.isArray(bDrafts.json) ? bDrafts.json : bDrafts.json?.data ?? []).map((d) => d.id);
check("tenant B list excludes tenant A drafts", !bIds.includes(draftId), `${bIds.length} drafts`);

// ---------- 4b. a scheduled post and a published post, so the chart has real bars ----------
// The history window is the last 14 days ending today, so a scheduled post
// has to fall on a day inside it to appear: one minute from now is still today.
const soon = new Date(Date.now() + 60_000).toISOString();
const sched = await api(a.cookie, "POST", "/v1/web/posts", {
  title: "Scheduled soon",
  caption: "scheduled caption",
  platforms: ["ig"],
  intent: "schedule",
  scheduledAt: soon,
});
check("schedule post 200/201", sched.status === 200 || sched.status === 201, `got ${sched.status}`);
const pub = await api(a.cookie, "POST", "/v1/web/posts", {
  title: "Published now",
  caption: "published caption",
  platforms: ["ig"],
  intent: "publish",
});
check("publish post 200/201", pub.status === 200 || pub.status === 201, `got ${pub.status}`);
check("scheduling rejects a past time", (await api(a.cookie, "POST", "/v1/web/posts", { title: "x", caption: "y", platforms: ["ig"], intent: "schedule", scheduledAt: new Date(Date.now() - 3600_000).toISOString() })).status === 422);

// ---------- 5. analytics history ----------
const hist = await api(a.cookie, "GET", "/v1/analytics/history");
const days = hist.json?.days ?? hist.json?.data?.days ?? [];
check("analytics history 200", hist.status === 200, `got ${hist.status}`);
check("analytics history has 14 days", days.length === 14, `${days.length} days`);
const sum = (k) => days.reduce((n, d) => n + (d[k] ?? 0), 0);
check("history counts the published post", sum("published") === 1, `published=${sum("published")}`);
check("history counts the scheduled post", sum("scheduled") === 1, `scheduled=${sum("scheduled")}`);

// ---------- 6. screenshots from the real UI, signed in as tenant A ----------
const host = new URL(WEB).hostname;
await browser.contexts()[0].addCookies([
  { name: "bb_session", value: a.cookie.split("=")[1], domain: host, path: "/", httpOnly: true },
]);

const shots = [
  ["/app/drafts", "01-drafts"],
  ["/app/approvals", "02-approvals"],
  ["/app/accounts", "03-accounts"],
  ["/app/analytics", "04-analytics"],
  ["/app", "05-home"],
];
for (const [route, name] of shots) {
  const res = await page.goto(`${WEB}${route}`, { waitUntil: "networkidle" }).catch(() => null);
  await page.waitForTimeout(1500);
  const file = path.join(SHOTS, `${name}.png`);
  await page.screenshot({ path: file, fullPage: true });
  const size = fs.existsSync(file) ? fs.statSync(file).size : 0;
  check(`screenshot ${name}`, size > 20_000, `${size} bytes, ${res?.status() ?? "?"}`);
}

// analytics chart must actually be drawn
await page.goto(`${WEB}/app/analytics`, { waitUntil: "networkidle" });
await page.waitForTimeout(1500);
const bars = await page.locator('[data-testid="history-chart"] [data-value]').count();
check("analytics chart renders bars", bars >= 28, `${bars} bars`);
const totalsText = await page.locator('[data-testid="total-scheduled"]').innerText().catch(() => "");
check("analytics totals are real numbers", /^\d+$/.test(totalsText.trim()), totalsText);

const draftsText = await page.goto(`${WEB}/app/drafts`, { waitUntil: "networkidle" });
await page.waitForTimeout(1500);
const draftsBody = await page.locator("body").innerText();
check("drafts page lists the created draft", draftsBody.includes("Tenant A draft"));

// connect must fail with a explained reason, not navigate to a dead route
await page.goto(`${WEB}/app/accounts`, { waitUntil: "networkidle" });
await page.waitForTimeout(1200);
const connectBtn = page.getByRole("button", { name: /^connect$/i }).first();
const hadConnect = await connectBtn.count();
if (hadConnect > 0) {
  const before = page.url();
  await connectBtn.click();
  await page.waitForTimeout(2500);
  check("connect stays on the accounts page", page.url() === before, page.url());
  const body = await page.locator("body").innerText();
  const notice = /needs OAuth app credentials before it can be linked/i.test(body);
  if (!notice) console.log("BODYLINES", body.split("\n").filter((l) => /through|credential|Connect|connected/i.test(l)).slice(0, 6).join(" || "));
  check("connect explains the missing credentials", notice, notice ? "exact notice text on screen" : body.slice(0, 120).replace(/\n/g, " | "));
  await page.screenshot({ path: path.join(SHOTS, "06-connect-notice.png"), fullPage: true });
} else {
  check("connect button present on accounts", false, "no Connect button found");
}

await browser.close();

console.log(`\nTALLY ${pass} passed, ${fails.length} failed`);
if (fails.length) console.log("FAILED: " + fails.join(" | "));
process.exit(fails.length ? 1 : 0);
