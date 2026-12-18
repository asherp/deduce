// Minimal Cashu wallet for a deduce mint. No dependencies: secp256k1 on
// BigInt and SHA-256 from WebCrypto. Test tool only: the curve math is not
// constant time and DLEQ proofs are not checked.

// ---------- secp256k1 ----------
const P = 2n ** 256n - 2n ** 32n - 977n;
const N = 0xfffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141n;
const G = {
  x: 0x79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798n,
  y: 0x483ada7726a3c4655da4fbfc0e1108a8fd17b448a68554199c47d08ffb10d4b8n,
};

const mod = (a, m = P) => ((a % m) + m) % m;

function inv(a, m = P) {
  let [r0, r1, s0, s1] = [mod(a, m), m, 1n, 0n];
  while (r1 !== 0n) {
    const q = r0 / r1;
    [r0, r1] = [r1, r0 - q * r1];
    [s0, s1] = [s1, s0 - q * s1];
  }
  return mod(s0, m);
}

function pow(b, e, m = P) {
  let r = 1n;
  b = mod(b, m);
  for (; e > 0n; e >>= 1n) {
    if (e & 1n) r = (r * b) % m;
    b = (b * b) % m;
  }
  return r;
}

// Points are {x, y}; null is the point at infinity.
function add(a, b) {
  if (!a) return b;
  if (!b) return a;
  let l;
  if (a.x === b.x) {
    if (mod(a.y + b.y) === 0n) return null;
    l = mod(3n * a.x * a.x * inv(2n * a.y));
  } else {
    l = mod((b.y - a.y) * inv(b.x - a.x));
  }
  const x = mod(l * l - a.x - b.x);
  return { x, y: mod(l * (a.x - x) - a.y) };
}

function mul(k, pt) {
  let r = null;
  for (k = mod(k, N); k > 0n; k >>= 1n) {
    if (k & 1n) r = add(r, pt);
    pt = add(pt, pt);
  }
  return r;
}

const neg = (pt) => pt && { x: pt.x, y: mod(-pt.y) };

const hex = (bytes) => Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
const unhex = (s) => Uint8Array.from(s.match(/../g) || [], (h) => parseInt(h, 16));

function compress(pt) {
  return (pt.y & 1n ? "03" : "02") + pt.x.toString(16).padStart(64, "0");
}

function decompress(h) {
  if (!/^0[23][0-9a-f]{64}$/i.test(h)) return null;
  const x = BigInt("0x" + h.slice(2));
  if (x >= P) return null;
  const rhs = mod(x ** 3n + 7n);
  let y = pow(rhs, (P + 1n) / 4n);
  if (mod(y * y) !== rhs) return null;
  if ((y & 1n) !== (h.startsWith("03") ? 1n : 0n)) y = P - y;
  return { x, y };
}

async function sha256(bytes) {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
}

const concat = (...parts) => {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let o = 0;
  for (const p of parts) { out.set(p, o); o += p.length; }
  return out;
};

// NUT-00 hash_to_curve.
const DOMAIN = new TextEncoder().encode("Secp256k1_HashToCurve_Cashu_");
export async function hashToCurve(secret) {
  const msgHash = await sha256(concat(DOMAIN, new TextEncoder().encode(secret)));
  for (let counter = 0; counter < 65536; counter++) {
    const c = new Uint8Array(4);
    new DataView(c.buffer).setUint32(0, counter, true);
    const pt = decompress("02" + hex(await sha256(concat(msgHash, c))));
    if (pt) return pt;
  }
  throw new Error("no valid point found");
}

function randomScalar() {
  for (;;) {
    const k = BigInt("0x" + hex(crypto.getRandomValues(new Uint8Array(32))));
    if (k > 0n && k < N) return k;
  }
}

// ---------- helpers ----------
/** Powers of two that sum to n, largest first. */
export function split(n) {
  const parts = [];
  for (let bit = 2 ** 30; bit >= 1; bit /= 2) if (n & bit) parts.push(bit);
  return parts;
}

const sum = (proofs) => proofs.reduce((n, p) => n + p.amount, 0);

/** Cashu v3 token: `cashuA` + base64url(JSON). */
export function encodeToken(mintUrl, unit, proofs) {
  const json = JSON.stringify({ token: [{ mint: mintUrl, proofs }], unit });
  return "cashuA" + btoa(json).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export class MintError extends Error {
  constructor(status, body) {
    super(`mint refused (${status}): ${body}`);
    this.status = status;
    this.body = body;
  }
}

// ---------- wallet ----------
/**
 * Wallet for one model at one deduce mint. Proofs live in `storage`
 * (localStorage in the browser) under one key, as
 * { in: [proof], out: [proof], pending: { in: [proof], out: [proof] } }.
 */
export class DeduceWallet {
  /**
   * @param base     URL prefix that reaches the mint (here the Flask proxy).
   * @param mintUrl  The mint's own URL: names the storage key and goes in tokens.
   */
  constructor({ base, mintUrl, storage, model = null }) {
    this.base = base.replace(/\/$/, "");
    this.mintUrl = mintUrl;
    this.storage = storage;
    this.model = model;
  }

  async http(path, body) {
    const r = await fetch(this.base + path, body === undefined ? {} : {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const text = await r.text();
    if (!r.ok) throw new MintError(r.status, text);
    return JSON.parse(text);
  }

  /** Fetch the offer and both keysets, then settle anything left pending. */
  async open() {
    this.info = await this.http("/v1/deduce/info");
    this.offer = this.model ? this.info.offers.find((o) => o.model === this.model) : this.info.offers[0];
    if (!this.offer) throw new Error(`mint does not offer ${this.model || "any model"}`);
    this.model = this.offer.model;
    this.storageKey = `deduce:${this.mintUrl}:${this.model}`;

    const { keysets } = await this.http("/v1/keysets");
    this.keysets = {};
    for (const dir of ["in", "out"]) {
      const unit = this.unit(dir);
      const ks = keysets.find((k) => k.unit === unit && k.active);
      if (!ks) throw new Error(`mint has no active keyset for ${unit}`);
      const { keysets: [full] } = await this.http(`/v1/keys/${ks.id}`);
      this.keysets[dir] = { id: ks.id, keys: full.keys };
    }
    await this.recoverPending();
    return this;
  }

  unit(dir) {
    return `${this.model}:${dir}`;
  }

  // ----- storage -----
  read() {
    const empty = { in: [], out: [], pending: { in: [], out: [] } };
    try {
      return { ...empty, ...JSON.parse(this.storage.getItem(this.storageKey) || "{}") };
    } catch {
      return empty;
    }
  }

  write(state) {
    this.storage.setItem(this.storageKey, JSON.stringify(state));
  }

  balance(dir) {
    return sum(this.read()[dir]);
  }

  // ----- blinding -----
  /** Blinded messages for `amounts`, with the secrets needed to unblind. */
  async outputs(dir, amounts) {
    const id = this.keysets[dir].id;
    return Promise.all(amounts.map(async (amount) => {
      const secret = hex(crypto.getRandomValues(new Uint8Array(32)));
      const r = randomScalar();
      const B_ = compress(add(await hashToCurve(secret), mul(r, G)));
      return { secret, r, message: { amount, id, B_ } };
    }));
  }

  /** Unblind signatures on the first `sigs.length` outputs into proofs. */
  unblind(dir, sigs, outs) {
    const { id, keys } = this.keysets[dir];
    if (sigs.length > outs.length) throw new Error(`${sigs.length} signatures for ${outs.length} outputs`);
    return sigs.map((sig, i) => {
      const K = decompress(keys[sig.amount] || "");
      const C_ = decompress(sig.C_);
      if (sig.id !== id || !K || !C_) throw new Error("signature from an unknown keyset or amount");
      const C = add(C_, neg(mul(outs[i].r, K)));
      return { amount: sig.amount, id, secret: outs[i].secret, C: compress(C) };
    });
  }

  // ----- buying -----
  /**
   * Buy `units` through a NUT-04 Lightning quote. `onInvoice` receives the
   * quote so a caller can show the invoice; with the mint's
   * `--dev-fake-lightning` it is paid automatically.
   */
  async topUp(dir, units, onInvoice = () => {}) {
    const quote = await this.http("/v1/mint/quote/bolt11", { amount: units, unit: this.unit(dir) });
    onInvoice(quote);
    for (let tries = 0, state = quote.state; state !== "PAID"; tries++) {
      if (tries >= 60) throw new Error("invoice not paid after 60 s (is the mint running with --dev-fake-lightning?)");
      await new Promise((r) => setTimeout(r, 1000));
      state = (await this.http(`/v1/mint/quote/bolt11/${quote.quote}`)).state;
    }
    const outs = await this.outputs(dir, split(units));
    const { signatures } = await this.http("/v1/mint/bolt11", { quote: quote.quote, outputs: outs.map((o) => o.message) });
    const proofs = this.unblind(dir, signatures, outs);
    const state = this.read();
    state[dir].push(...proofs);
    this.write(state);
    return sum(proofs);
  }

  // ----- spending -----
  /**
   * Take proofs worth exactly `amount` out of the spendable set and park
   * them under `pending`. Swaps at the mint first if no exact set exists.
   */
  async take(dir, amount) {
    let state = this.read();
    if (sum(state[dir]) < amount) {
      throw new Error(`not enough ${this.unit(dir)} units: need ${amount}, have ${sum(state[dir])}`);
    }
    let picked = pickExact(state[dir], amount);
    if (!picked) {
      // Smallest proofs first until covered, then swap for exact + remainder.
      const sorted = [...state[dir]].sort((a, b) => a.amount - b.amount);
      const inputs = [];
      while (sum(inputs) < amount) inputs.push(sorted.shift());
      const amounts = [...split(amount), ...split(sum(inputs) - amount)];
      const outs = await this.outputs(dir, amounts);
      const { signatures } = await this.http("/v1/swap", { inputs, outputs: outs.map((o) => o.message) });
      const fresh = this.unblind(dir, signatures, outs);
      state = this.read();
      const spent = new Set(inputs.map((p) => p.secret));
      state[dir] = [...state[dir].filter((p) => !spent.has(p.secret)), ...fresh];
      this.write(state);
      picked = pickExact(state[dir], amount);
    }
    const secrets = new Set(picked.map((p) => p.secret));
    state[dir] = state[dir].filter((p) => !secrets.has(p.secret));
    state.pending[dir].push(...picked);
    this.write(state);
    return picked;
  }

  /**
   * Ask the mint which pending proofs it still honours and move those back
   * to spendable; the rest were spent. Run after any failed request.
   */
  async recoverPending() {
    const state = this.read();
    for (const dir of ["in", "out"]) {
      const pending = state.pending[dir];
      if (!pending.length) continue;
      const Ys = await Promise.all(pending.map(async (p) => compress(await hashToCurve(p.secret))));
      const { states } = await this.http("/v1/checkstate", { Ys });
      // PENDING means the mint still holds them for a request in flight and
      // may yet spend them, so they stay parked until it decides.
      const byY = new Map(states.map((s) => [s.Y, s.state]));
      state[dir].push(...pending.filter((_, i) => byY.get(Ys[i]) === "UNSPENT"));
      state.pending[dir] = pending.filter((_, i) => byY.get(Ys[i]) === "PENDING");
    }
    this.write(state);
  }

  /**
   * Pay for and send one chat request: `promptTokens` input units and
   * `maxTokens` output units. Unused output comes back as blinded change.
   */
  async ask(messages, promptTokens, maxTokens) {
    if (maxTokens > this.offer.max_output_tokens) {
      throw new Error(`max_tokens ${maxTokens} is above the mint's limit ${this.offer.max_output_tokens}`);
    }
    const inputs = await this.take("in", promptTokens);
    let outputs;
    try {
      outputs = await this.take("out", maxTokens);
    } catch (e) {
      await this.recoverPending();
      throw e;
    }
    // One blank per bit of the largest possible change, in each unit. Input
    // change covers cached tokens billed at the cached rate, or a prompt
    // that counted lower than what was paid.
    const blanks = await this.outputs("out", Array(maxTokens.toString(2).length).fill(0));
    const inBlanks = await this.outputs("in", Array(Math.max(promptTokens, 1).toString(2).length).fill(0));

    let resp;
    try {
      resp = await this.http("/v1/deduce/chat", {
        model: this.model,
        messages,
        input_token: encodeToken(this.mintUrl, this.unit("in"), inputs),
        output_token: encodeToken(this.mintUrl, this.unit("out"), outputs),
        max_tokens: maxTokens,
        change_outputs: blanks.map((b) => b.message),
        input_change_outputs: inBlanks.map((b) => b.message),
      });
    } catch (e) {
      // Tokens the mint released come back; tokens it kept are dropped.
      await this.recoverPending().catch(() => {});
      throw e;
    }

    const change = this.unblind("out", resp.change || [], blanks);
    if (sum(change) !== resp.change_amount) {
      throw new Error(`mint signed ${sum(change)} units of change but announced ${resp.change_amount}`);
    }
    const inChange = this.unblind("in", resp.input_change || [], inBlanks);
    if (sum(inChange) !== (resp.input_change_amount || 0)) {
      throw new Error(`mint signed ${sum(inChange)} input units of change but announced ${resp.input_change_amount}`);
    }
    const state = this.read();
    state.out.push(...change);
    state.in.push(...inChange);
    // Only this request's proofs were spent; others may still be in flight.
    const sent = new Set([...inputs, ...outputs].map((p) => p.secret));
    for (const dir of ["in", "out"]) state.pending[dir] = state.pending[dir].filter((p) => !sent.has(p.secret));
    this.write(state);
    return {
      content: resp.content,
      usage: resp.usage,
      bill: resp.bill,
      inputPaid: promptTokens,
      outputPaid: maxTokens,
      change: resp.change_amount,
      inputChange: resp.input_change_amount || 0,
    };
  }
}

/** Proofs summing to exactly `amount`, or null. Greedy, largest first, which
 *  is exact whenever the proofs are powers of two and an exact set exists. */
function pickExact(proofs, amount) {
  const picked = [];
  let left = amount;
  for (const p of [...proofs].sort((a, b) => b.amount - a.amount)) {
    if (p.amount <= left) { picked.push(p); left -= p.amount; }
  }
  return left === 0 ? picked : null;
}
