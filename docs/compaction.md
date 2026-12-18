# Compaction: when a wallet should summarize, and how mints advise it

A chat client resends the whole conversation on every turn. With a prompt
cache, the old part is billed at the cached rate, but it is still billed, and
it grows every turn. Replacing the history by a summary costs one summary call
and saves the reread of what the summary dropped on every later turn. Whether
that pays depends on the mint's prices, above all on how cheap cached input
is. So each deduce mint publishes, per model, the thresholds its own prices
imply, and the wallet reads them.

The code is `crates/deduce-billing/src/compaction.rs`. The mint derives the
hints in `crates/deduce-mint/src/config.rs` and publishes them in the offer at
`GET /v1/deduce/info`. Run `cargo run -p deduce-billing --example compaction`
for the numbers below. The interactive version of the model is the
[break-even dashboard](https://claude.ai/artifact/Vifauk4CC7EWPVsLLahMgv)
(source in the project files, `deduce-dashboards/compaction-break-even.html`);
`compaction::simulate` is a port of its simulation.

## 1. The break-even model

Let the prompt hold C tokens of history. Prices per token: input `R`, output
`O`, cached reads `c·R`, and a cache-write surcharge `w` on uncached input
(Anthropic charges 25% for a 5-minute write; deduce mints charge none, since
they bill uncached input at the plain input price). Let `r` be the summary
size as a share of what it summarizes.

Compacting now costs, once:

- reading C for the summary call: `s·C·R`, where `s = c` if the wallet asks
  for the summary within the cache TTL (the history is then a cached prefix
  under the mint's published rule) and `s = 1` if it does not;
- writing the summary: `r·C·O`;
- the next turn misses the cache on the summary: `r·C·R·(1 + w)`.

It saves, on every later turn that lands within the TTL, the cached reread of
what was dropped: `(1 − r)·C·c·R`.

C cancels, so the break-even is a number of turns, independent of how long
the conversation is:

```
n* = (s + r·O/R + r·(1 + w)) / ((1 − r)·c)
```

| Prices | `c` | summary misses cache (`s = 1`) | summary hits cache (`s = c`) |
|---|---|---|---|
| Sonnet-like: $3 in, $15 out, write +25% | 10% | 18.1 turns | 8.1 turns |
| DeepSeek-like: $0.15 in, $0.60 out | 2% | 83.3 turns | 28.9 turns |
| Example deduce mint: 200 / 700 sat per M | 10% | 16.1 turns | 6.1 turns |
| Devnet gemma3-4b: 80 / 300 sat per M | 10% | 16.4 turns | 6.4 turns |

All rows use `r = 10%`. The cached-read share dominates: at 2% cached reads,
keeping the history costs so little that a summary needs four to five times as
many turns to pay back. If cached tokens were free (`c = 0`), compaction would
never pay on price alone. The left column matches the dashboard's figures; the
mint publishes the right one, because a deduce wallet can make the summary
call hit the cache on purpose (send the history plus "summarize" before the
TTL runs out) and the mint's rule guarantees the hit.

What the turn count leaves out: the context window (a hard limit, not a
price), idle gaps longer than the TTL (every turn after one is a cold reread,
so compacting before a long pause pays after about two turns), and quality,
since summaries lose detail.

## 2. What the mint advertises

`ModelOffer.compaction` (`CompactionHints` in `deduce-protocol`):

| Field | Meaning | How the mint derives it |
|---|---|---|
| `breakeven_turns` | turns after which a summary has paid for itself | `ceil(n*)`, summary hitting the cache |
| `trigger_tokens` | prompt size at which to compact once | `2^ceil(log2(n*·a / (1 − r)))`, capped at the largest power of two ≤ ¾ of the context window if the operator sets one |
| `log2_switch_tokens` | conversation size past which to use log2 compaction | `2^ceil(log2((2 − r)·T))`, about twice the trigger |
| `summary_block_log2` | log2 summary blocks are `2^k` tokens | `k = round(log2(r·T/4))`, raised until `2^k` is a whole number of cache blocks |
| `log2_premium_ppm` | what log2 costs over compacting at the trigger | simulated over 2,000 turns |
| `summary_ratio_ppm`, `turn_tokens` | the assumptions behind the above (`r`, `a`) | config, default 10% and 2,048 |

The trigger: compacting at T leaves `r·T`, so the next compaction comes
`(1 − r)·T / a` turns later, where `a` is the tokens added per turn. Setting
that equal to `n*` means every compaction has time to pay for itself before
the next. With a fixed `r`, compacting more often is always cheaper on paper,
which is a flaw of the model (a summary of 2,000 tokens is not 10% of them),
so the break-even is the floor that keeps the schedule honest. A wallet whose
turns are bigger or smaller than `turn_tokens` can rescale: `T ≈ n*·a / (1 − r)`.

Derived values for the example config (`crates/deduce-mint/mint.example.toml`,
Qwen3-32B at 200 / 700 sat per M, 10% cached, 40,960-token window):
break-even 7 turns, trigger 16,384 tokens, log2 past 32,768, 512-token
blocks, log2 costs about 55% more than folding at the trigger.

Operators can override any value, change the assumptions, or turn the hints
off in `[models.compaction]`. The hints are advice: no bill depends on them,
and the wallet never has to trust them. It can recompute them from the
published prices with the same crate.

## 3. The log2 ("binary counter") scheme

Recent turns stay verbatim. Once the verbatim tail reaches half the trigger,
its oldest quarter-trigger of turns is summarized into a **leaf block** of
`2^k` tokens. Blocks have levels: a level-j block covers `2^j` leaves. When two
blocks of the same level exist, they are summarized together into one block of
the next level, still `2^k` tokens, and carries cascade like binary addition.
After n leaves, the blocks present are exactly the 1-bits of n, so the prompt
holds `popcount(n) ≤ log2(n) + 1` blocks plus the tail.

The prompt is ordered oldest and highest level first. A merge at level j
happens once every `2^j` leaves and rewrites only blocks from level j down, so
everything in front of the oldest block touched stays a cached prefix. Half of
all leaves merge nothing at all.

Because every block is the same size, a turn's share of the prompt shrinks
with its age only as fast as the levels grow: content from a level-j block
keeps about `r / 2^j` of its tokens per leaf, so a turn's detail falls off
roughly as one over its age. Compacting at the trigger again and again
instead summarizes its own summary each time, and the earliest turns shrink
by `r` at every fold: exponential in the number of folds.

**What it costs.** On price alone, log2 does not beat folding at the trigger.
In the simulation it costs 55 to 62% more over 2,000 turns at all four price
lists above. The reason is the cache: after each leaf, the verbatim turns that
stay behind it are no longer a prefix match, so they are read once more at the
full input price, about one extra full-price read of every turn. Folding at
the trigger rereads only the small summary. Both are far cheaper than never
compacting (log2 is about 18 times cheaper than resending everything at 1,000
turns at the example mint's prices).

So the mint does not claim a cost crossover. `log2_switch_tokens` marks where
folding at the trigger would begin to summarize its own summaries (the second
fold), and `log2_premium_ppm` states the price of switching. The wallet
weighs retention against that premium. Shrinking the verbatim tail lowers the
premium and keeps less recent text verbatim.

## 4. Cashu note mapping

One deduce unit is one token, and Cashu amounts are sums of power-of-two
notes. The log2 schedule has the same shape:

| Log2 compaction | Cashu |
|---|---|
| block covering `2^j` leaves | note of `2^j` units |
| blocks present after n leaves = 1-bits of n | notes for amount n = 1-bits of n |
| merge two level-j blocks into one level-(j+1) block | swap two `2^j` notes for one `2^(j+1)` note |
| a carry cascades through levels | a swap that consolidates several notes |
| block size `2^k` tokens | paying a block's tokens is one `2^k` note of `:in` units |

The last row is why block sizes are powers of two: a block that is cached or
not, as a unit, is billed as one note, and the wallet's note for it is the
same size every time. The cache rule's `block_tokens` (16 at the example mint)
divides `2^k`, so a summary block never ends mid cache block.

## 5. What the wallet does with the hints

`deduce_billing::compaction::advise(hints, prompt_tokens, conversation_tokens)`
returns `Keep`, `CompactNow` or `Log2 { block_log2 }`. The Android wallet:

- shows each model's hints on the Mint tab (trigger, break-even, log2 switch,
  block size, premium);
- on the Chat tab, shows a line once the prompt passes the trigger or the
  switch. The app sends one prompt per request for now, so the prompt is the
  whole conversation; when multi-turn chat lands, `conversation_tokens` is the
  total sent verbatim so far.

The CLI prints the hints in `deduce info`. The wallet does not summarize
anything yet: running the summary call, keeping raw turns on the phone keyed
by hash, and the block bookkeeping are the next step.

## 6. Prior art

From the [prior-art survey](https://claude.ai/artifact/MCZe4LnzzeQcbduBcbJ3ZY),
Dec 2026:

- **[Lossless Context Management](https://arxiv.org/abs/2605.04050)** (LCM, Feb
  2026) and its plugin
  **[lossless-claw](https://github.com/Martian-Engineering/lossless-claw)**: a
  DAG of summaries over an immutable raw log, with ids the agent can expand
  back to the originals; leaf summaries condense with fan-in 4, depth 1 by
  default. lossless-claw defers compaction while the provider's cache is hot.
  The closest system; not log-scale, and no prices.
- **[lossless-claw issue #290](https://github.com/Martian-Engineering/lossless-claw/issues/290)**:
  compact only when savings over the next ~10 turns beat the compaction cost,
  from per-model prices. The closest cost-aware trigger; one vendor's fixed
  prices, cache accounting trusted.
- **[Exponential histogram](https://twitter.github.io/algebird/datatypes/approx/exponential_histogram.html)**
  (Datar, Gionis, Indyk, Motwani, 2002): power-of-two buckets merging like a
  binary counter. The same schedule as log2 compaction, outside LLMs; also the
  pattern behind binomial heaps, Bentley-Saxe and LSM trees.
- **[TokenPilot](https://arxiv.org/abs/2606.17016)** (2026): keeps prefixes
  stable and evicts in batches for cache hits.
- **[Recursive summarization](https://arxiv.org/abs/2308.15022)** (2023), the
  [Hierarchical Aggregate Tree](https://arxiv.org/abs/2406.06124) (2024),
  [RAPTOR](https://arxiv.org/abs/2401.18059) (2024): summary trees, not
  cache-aware.
- **[MemGPT / Letta](https://arxiv.org/abs/2310.08560)**,
  **[Git Context Controller](https://arxiv.org/abs/2508.00031)**, Entire:
  memory tiers and git as memory with pointers to full history.
- **[Can I Buy Your KV Cache?](https://arxiv.org/abs/2606.13361)** (2026): a
  market for precomputed KV, paid per load. The closest market idea.

What looks new here: a merge schedule chosen for the prefix cache, with a
bound on how much of the prefix a merge can touch; compaction decided by the
client from verifiable prices that competing mints publish, rather than from
one provider's price sheet; and privacy as a side effect, since raw turns stay
on the phone and hosts see only summaries. Several of the sources above are
2026 preprints, and some were read only through search summaries; check them
before citing.
