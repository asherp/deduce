import { DeduceWallet } from "./cashu.js";

const $ = (id) => document.getElementById(id);
const fmt = (n) => n.toLocaleString("en-US");

let wallet;
let messages = [];

function status(text, bad = false) {
  $("status").textContent = text;
  $("status").classList.toggle("bad", bad);
}

function refresh() {
  $("bal-in").textContent = fmt(wallet.balance("in"));
  $("bal-out").textContent = fmt(wallet.balance("out"));
  $("stored-json").textContent = `${wallet.storageKey}\n` + JSON.stringify(wallet.read(), null, 2);
}

function fact(label, value) {
  const div = document.createElement("div");
  div.append(Object.assign(document.createElement("dt"), { textContent: label }));
  div.append(Object.assign(document.createElement("dd"), { textContent: value }));
  return div;
}

function bubble(role, text) {
  const el = Object.assign(document.createElement("div"), { className: `msg ${role}`, textContent: text });
  $("chat").append(el);
  el.scrollIntoView({ block: "nearest" });
  return el;
}

/** Sats for `units` tokens at a per-million msat price. */
const sats = (units, msatPerMtok) => ((units * msatPerMtok) / 1e9).toFixed(3);

async function countTokens(msgs) {
  const r = await fetch("/count", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ messages: msgs }) });
  if (!r.ok) throw new Error(`could not count prompt tokens: ${await r.text()}`);
  return (await r.json()).tokens;
}

// Live count of what the draft would cost in input units. The whole
// conversation is resent each turn, so earlier turns are part of the count.
let countTimer;
let countSeq = 0;

function showCount(text, bad = false) {
  $("count").textContent = text;
  $("count").classList.toggle("bad", bad);
}

function scheduleCount() {
  clearTimeout(countTimer);
  const seq = ++countSeq; // drops replies to drafts that have since changed
  const text = $("prompt").value.trim();
  if (!text || !wallet?.storageKey) return showCount("");
  countTimer = setTimeout(async () => {
    try {
      const n = await countTokens([...messages, { role: "user", content: text }]);
      if (seq !== countSeq) return;
      const have = wallet.balance("in");
      const history = messages.length ? " (includes earlier turns)" : "";
      if (n > have) showCount(`${fmt(n)} input units${history} · only ${fmt(have)} available`, true);
      else showCount(`${fmt(n)} input units${history}`);
    } catch (e) {
      if (seq === countSeq) showCount(e.message, true);
    }
  }, 250);
}

async function busy(button, work) {
  button.disabled = true;
  try {
    await work();
  } catch (e) {
    status(e.message, true);
  } finally {
    button.disabled = false;
    if (wallet?.storageKey) refresh();
    scheduleCount();
  }
}

async function init() {
  const { mint_url } = await (await fetch("/config")).json();
  wallet = await new DeduceWallet({ base: "/mint", mintUrl: mint_url, storage: localStorage }).open();
  const o = wallet.offer;
  $("mint").replaceChildren(
    fact("Name", wallet.info.name),
    fact("URL", mint_url),
    fact("Model", o.model),
    fact("Input price", `${fmt(o.input.msat_per_mtok / 1000)} sat / M tokens`),
    fact("Output price", `${fmt(o.output.msat_per_mtok / 1000)} sat / M tokens`),
    fact("Max output", `${fmt(o.max_output_tokens)} tokens`),
  );
  $("max-tokens").max = o.max_output_tokens;
  $("max-tokens").value = Math.min(256, o.max_output_tokens);
  refresh();
}

for (const form of document.querySelectorAll("[data-topup]")) {
  form.addEventListener("submit", (ev) => {
    ev.preventDefault();
    const dir = form.dataset.topup;
    const units = Number(form.querySelector("input").value);
    busy(form.querySelector("button"), async () => {
      status(`Requesting an invoice for ${fmt(units)} ${wallet.unit(dir)} units…`);
      const got = await wallet.topUp(dir, units, () => status("Waiting for the invoice to be paid…"));
      const price = wallet.offer[dir === "in" ? "input" : "output"].msat_per_mtok;
      status(`Minted ${fmt(got)} ${wallet.unit(dir)} units (${sats(got, price)} sat at this mint's price).`);
    });
  });
}

$("composer").addEventListener("submit", (ev) => {
  ev.preventDefault();
  const text = $("prompt").value.trim();
  if (!text) return;
  const maxTokens = Number($("max-tokens").value);
  busy($("send"), async () => {
    const next = [...messages, { role: "user", content: text }];
    status("Counting prompt tokens…");
    const promptTokens = await countTokens(next);
    bubble("user", text);
    $("prompt").value = "";
    status(`Paying ${fmt(promptTokens)} input + ${fmt(maxTokens)} output units…`);
    const a = await wallet.ask(next, promptTokens, maxTokens);
    messages = [...next, { role: "assistant", content: a.content }];
    const el = bubble("assistant", a.content);
    el.append(Object.assign(document.createElement("span"), {
      className: "receipt",
      textContent:
        `paid ${fmt(a.inputPaid)} in + ${fmt(a.outputPaid)} out · ` +
        `used ${fmt(a.usage.input_tokens)} in + ${fmt(a.usage.output_tokens)} out · ` +
        `change ${fmt(a.inputChange)} in + ${fmt(a.change)} out` +
        (a.bill?.cached_tokens ? ` · ${fmt(a.bill.cached_tokens)} cached` : ""),
    }));
    status("");
  });
});

$("prompt").addEventListener("input", scheduleCount);

$("prompt").addEventListener("keydown", (ev) => {
  if (ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) $("composer").requestSubmit();
});

$("reset").addEventListener("click", () => {
  messages = [];
  $("chat").replaceChildren();
  status("");
  scheduleCount();
});

$("forget").addEventListener("click", () => {
  if (!confirm("Delete every token stored for this mint and model? They cannot be recovered.")) return;
  localStorage.removeItem(wallet.storageKey);
  refresh();
  status("Stored tokens deleted.");
});

init().catch((e) => {
  $("mint").replaceChildren(fact("Status", "not connected"));
  status(`${e.message}. Is the mint running?`, true);
});
