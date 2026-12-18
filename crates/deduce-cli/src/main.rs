//! `deduce`: a command-line wallet for deduce mints. Same core
//! (`deduce-client`) as the Android app, so it doubles as a test harness.
//!
//!   deduce --mint http://127.0.0.1:3338 info
//!   deduce buy qwen3-32b in cashuB...       # sat ecash from an accepted mint
//!   deduce balance
//!   deduce ask qwen3-32b "What does a Cashu mint do?" --max-tokens 256

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use deduce_client::deduce_protocol::ModelId;
use deduce_client::{Client, parse_direction};

#[derive(Parser)]
#[command(name = "deduce", about = "Wallet for deduce inference units")]
struct Cli {
    /// Mint URL.
    #[arg(long, env = "DEDUCE_MINT", default_value = "http://127.0.0.1:3338")]
    mint: String,
    /// Wallet directory (seed, store, tokenizer cache).
    #[arg(long, env = "DEDUCE_WALLET_DIR")]
    dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the mint's models, prices and accepted mints.
    Info,
    /// Show units held at this mint.
    Balance,
    /// Buy units with sat ecash from an accepted mint. Use "-" to read the token from stdin.
    Buy { model: String, direction: String, token: String },
    /// Count a prompt's input tokens without sending it.
    Count {
        model: String,
        prompt: String,
        #[arg(long)]
        system: Option<String>,
    },
    /// Pay for and send one prompt.
    Ask {
        model: String,
        prompt: String,
        #[arg(long)]
        system: Option<String>,
        /// Output cap (prepaid; unused units come back as change).
        #[arg(long)]
        max_tokens: Option<u32>,
        /// Pay for this many prompt tokens instead of counting.
        #[arg(long)]
        prompt_tokens: Option<u64>,
    },
    /// Take units out as a token (to move them to another wallet).
    Send { model: String, direction: String, amount: u64 },
    /// Add an inference-unit token from this mint.
    Receive { token: String },
    /// List bills that broke a mint's published rule.
    Flags {
        /// Every mint, not just this one.
        #[arg(long)]
        all: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn default_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join(".deduce")
}

fn read_arg(s: String) -> Result<String, String> {
    if s != "-" {
        return Ok(s);
    }
    let mut buf = String::new();
    std::io::stdin().read_to_string(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf.trim().to_string())
}

fn dir_arg(s: &str) -> Result<deduce_client::deduce_protocol::Direction, String> {
    parse_direction(s).ok_or_else(|| format!("direction must be in or out, not {s:?}"))
}

async fn run(cli: Cli) -> Result<(), String> {
    let dir = cli.dir.unwrap_or_else(default_dir);
    let c = Client::open(&dir, &cli.mint).await.map_err(|e| e.to_string())?;
    let e = |e: deduce_client::ClientError| e.to_string();
    match cli.cmd {
        Cmd::Info => {
            let i = c.info().await.map_err(e)?;
            println!("{} ({})", i.name, c.mint_url());
            if let Some(op) = &i.operator {
                println!("operator: {op}");
            }
            if let Some(j) = &i.jurisdiction {
                println!("jurisdiction: {j}");
            }
            println!("models (price in sat per million tokens):");
            for o in &i.offers {
                println!(
                    "  {:<24} in {:>10}  out {:>10}  max output {}",
                    o.model.as_str(),
                    sat(o.input.msat_per_mtok),
                    sat(o.output.msat_per_mtok),
                    o.max_output_tokens
                );
                if let Some(c) = &o.cache {
                    println!(
                        "  {:<24} cached input at {}% of a unit; {} s TTL, {}-token blocks, min prefix {}",
                        "",
                        f64::from(c.cached_input_ppm) / 10_000.0,
                        c.ttl_secs,
                        c.block_tokens,
                        c.min_prefix_tokens
                    );
                }
                if let Some(h) = &o.compaction {
                    println!(
                        "  {:<24} compact at {} prompt tokens (pays off after {} turns); log2 past {}, {}-token blocks",
                        "",
                        h.trigger_tokens,
                        h.breakeven_turns,
                        h.log2_switch_tokens.map_or("-".into(), |t| t.to_string()),
                        1u64 << h.summary_block_log2.min(63)
                    );
                }
            }
            println!("accepts ecash from:");
            for m in &i.accepted_mints {
                println!("  {} ({})", m.url, m.unit);
            }
        }
        Cmd::Balance => {
            for b in c.balances().await.map_err(e)? {
                println!("{:<24} in {:>10}  out {:>10}", b.model.as_str(), b.input, b.output);
            }
        }
        Cmd::Buy { model, direction, token } => {
            let token = read_arg(token)?;
            let model = ModelId::new(model);
            let dir = dir_arg(&direction)?;
            let units = c.buy(&model, dir, &token).await.map_err(e)?;
            println!("bought {units} {}", dir.unit_for(&model));
        }
        Cmd::Count { model, prompt, system } => {
            let n = c.count_prompt(&ModelId::new(model), &Client::messages(system.as_deref(), &read_arg(prompt)?)).await.map_err(e)?;
            let how = if n.exact { "exact".to_string() } else { format!("estimate: {}", n.note.unwrap_or_default()) };
            println!("{} prompt tokens ({how})", n.tokens);
            if n.cached > 0 {
                println!("{} of them cached by this wallet's own history; bill at most {} input units", n.cached, n.input_units);
            }
        }
        Cmd::Ask { model, prompt, system, max_tokens, prompt_tokens } => {
            let model = ModelId::new(model);
            let msgs = Client::messages(system.as_deref(), &read_arg(prompt)?);
            let r = c.ask(&model, msgs, max_tokens, prompt_tokens).await.map_err(e)?;
            println!("{}", r.content);
            let info = c.info().await.map_err(e)?;
            let cost = info.offer(&model).map(|o| deduce_billing::cost_msat(&r.bill, o));
            eprintln!(
                "\n[paid {} in + {} out; billed {} in ({} of {} prompt tokens cached) + {} out; back {} in + {} out{}{}]",
                r.input_paid,
                r.output_paid,
                r.bill.input_units,
                r.bill.cached_tokens,
                r.bill.prompt_tokens,
                r.bill.output_units,
                r.input_change,
                r.change,
                if r.count.exact { "" } else { "; prompt count was an estimate" },
                cost.map(|m| format!("; {m} msat")).unwrap_or_default(),
            );
            for p in &r.problems {
                eprintln!("BILLING MISMATCH (flagged against this mint): {p}");
            }
        }
        Cmd::Send { model, direction, amount } => {
            println!("{}", c.send_units(&ModelId::new(model), dir_arg(&direction)?, amount).await.map_err(e)?);
        }
        Cmd::Flags { all } => {
            let flags = c.billing_flags(all).await;
            if flags.is_empty() {
                println!("no billing mismatches");
            }
            for f in flags {
                println!("{} {} at {}:", f.mint_url, f.model, f.at);
                for p in f.problems {
                    println!("  {p}");
                }
            }
        }
        Cmd::Receive { token } => {
            let (model, dir, n) = c.receive_units(&read_arg(token)?).await.map_err(e)?;
            println!("received {n} {}", dir.unit_for(&model));
        }
    }
    Ok(())
}

fn sat(msat_per_mtok: u64) -> String {
    let s = msat_per_mtok as f64 / 1000.0;
    if s.fract() == 0.0 { format!("{s:.0}") } else { format!("{s:.3}") }
}
