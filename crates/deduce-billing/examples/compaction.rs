//! Print the compaction hints and simulated costs for a few price lists.
//! `cargo run -p deduce-billing --example compaction`

use deduce_billing::compaction::{self, Assumptions, Plan, Prices, Strategy};

fn main() {
    let a = Assumptions::default();
    let cases = [
        ("Sonnet-like ($3/$15, cache 10%, write +25%)", Prices { input: 3.0, output: 15.0, cached_share: 0.1, write_surcharge: 0.25 }),
        ("DeepSeek-like ($0.15/$0.60, cache 2%)", Prices { input: 0.15, output: 0.6, cached_share: 0.02, write_surcharge: 0.0 }),
        ("Deduce example mint (200/700 sat, cache 10%)", Prices { input: 200.0, output: 700.0, cached_share: 0.1, write_surcharge: 0.0 }),
        ("Devnet gemma3-4b (80/300 sat, cache 10%)", Prices { input: 80.0, output: 300.0, cached_share: 0.1, write_surcharge: 0.0 }),
    ];
    for (name, p) in cases {
        let cold = compaction::breakeven_turns(&p, &Assumptions { summary_reads_cache: false, ..a }).unwrap();
        let warm = compaction::breakeven_turns(&p, &a).unwrap();
        let h = compaction::derive_from_prices(&p, 16, &a).unwrap();
        println!("{name}\n  break-even: {cold:.1} turns (summary misses cache), {warm:.1} (hits)\n  hints: {h:?}");
        let plan = Plan {
            trigger: h.trigger_tokens,
            block_log2: h.summary_block_log2,
            turns_per_leaf: compaction::turns_per_leaf(h.trigger_tokens, &a),
        };
        for n in [10u32, 50, 100, 200, 500, 1000] {
            let c = |s| compaction::simulate(&p, &a, &plan, s, n);
            let (x, y, z) = (c(Strategy::None), c(Strategy::AtTrigger), c(Strategy::Log2));
            println!(
                "  {n:>5} turns: none {:>10.4} once {:>10.4} log2 {:>10.4}   prompt {:>7.0} / {:>7.0} / {:>7.0}",
                x.cum[n as usize] / 1e6,
                y.cum[n as usize] / 1e6,
                z.cum[n as usize] / 1e6,
                x.prompt[n as usize],
                y.prompt[n as usize],
                z.prompt[n as usize]
            );
        }
    }
}
