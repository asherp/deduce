//! Choosing a mint for each fragment, and when to send it.
//!
//! Rules from the design doc:
//! - Fragments of one query go to different operators where possible, since
//!   one operator can link fragments by content.
//! - `Specific` fragments only go to mints the user marked trusted.
//! - `LocalOnly` fragments never leave the phone.
//! - Send order is shuffled and spread out with random delays.

use std::collections::HashSet;
use std::time::Duration;

use deduce_protocol::{MintInfo, ModelId};
use rand::Rng;
use rand::seq::{IndexedRandom, SliceRandom};
use thiserror::Error;

use crate::fragment::{Fragment, Sensitivity};

#[derive(Debug, Clone)]
pub struct KnownMint {
    pub url: String,
    pub info: MintInfo,
    pub trusted: bool,
}

impl KnownMint {
    /// Key used to keep fragments apart. Mints with no declared operator are
    /// treated as their own operator, which is optimistic (Sybil risk).
    fn operator_key(&self) -> &str {
        self.info.operator.as_deref().unwrap_or(&self.url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Assignment {
    Local,
    Remote {
        mint_url: String,
        model: ModelId,
        delay: Duration,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Routed {
    pub fragment_index: usize,
    pub assignment: Assignment,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RouteError {
    #[error("no eligible mint serves {model} for fragment {index}")]
    NoMint { index: usize, model: ModelId },
}

pub struct RoutePolicy {
    pub model: ModelId,
    /// Upper bound on the random delay before each send.
    pub max_jitter: Duration,
    /// Allow two fragments on one operator when there are more fragments
    /// than operators. If false, routing fails instead.
    pub allow_operator_reuse: bool,
}

/// Assign fragments to mints. The returned list is in send order, which is
/// shuffled and unrelated to fragment order.
pub fn route<R: Rng + ?Sized>(
    fragments: &[Fragment],
    mints: &[KnownMint],
    policy: &RoutePolicy,
    rng: &mut R,
) -> Result<Vec<Routed>, RouteError> {
    let mut order: Vec<&Fragment> = fragments.iter().collect();
    order.shuffle(rng);

    // Pick mints for the most constrained fragments first, so bland
    // fragments do not use up the trusted operators that specific ones
    // need. The send order stays the shuffled one.
    let mut by_constraint: Vec<(usize, &Fragment)> = order.iter().copied().enumerate().collect();
    by_constraint.sort_by_key(|(_, f)| std::cmp::Reverse(f.sensitivity));

    let mut used: HashSet<&str> = HashSet::new();
    let mut out: Vec<(usize, Routed)> = Vec::with_capacity(fragments.len());
    for (slot, f) in by_constraint {
        if f.sensitivity == Sensitivity::LocalOnly {
            out.push((
                slot,
                Routed {
                    fragment_index: f.index,
                    assignment: Assignment::Local,
                },
            ));
            continue;
        }
        let eligible: Vec<&KnownMint> = mints
            .iter()
            .filter(|m| {
                m.info
                    .offer(&policy.model)
                    .is_some_and(|o| o.max_output_tokens >= f.max_tokens)
            })
            .filter(|m| f.sensitivity == Sensitivity::Bland || m.trusted)
            .collect();
        let fresh: Vec<&KnownMint> = eligible
            .iter()
            .copied()
            .filter(|m| !used.contains(m.operator_key()))
            .collect();
        let pool = if !fresh.is_empty() {
            fresh
        } else if policy.allow_operator_reuse {
            eligible
        } else {
            Vec::new()
        };
        let Some(m) = pool.choose(rng) else {
            return Err(RouteError::NoMint {
                index: f.index,
                model: policy.model.clone(),
            });
        };
        used.insert(m.operator_key());
        let jitter_ms = policy.max_jitter.as_millis() as u64;
        let delay = Duration::from_millis(if jitter_ms == 0 {
            0
        } else {
            rng.random_range(0..=jitter_ms)
        });
        out.push((
            slot,
            Routed {
                fragment_index: f.index,
                assignment: Assignment::Remote {
                    mint_url: m.url.clone(),
                    model: policy.model.clone(),
                    delay,
                },
            },
        ));
    }
    out.sort_by_key(|(slot, _)| *slot);
    Ok(out.into_iter().map(|(_, r)| r).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use deduce_protocol::{ModelOffer, TokenizerRef, UnitTerms};
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn mint(url: &str, operator: &str, trusted: bool) -> KnownMint {
        let terms = UnitTerms {
            msat_per_mtok: 100_000,
            keyset_ids: vec![],
        };
        KnownMint {
            url: url.into(),
            trusted,
            info: MintInfo {
                name: url.into(),
                operator: Some(operator.into()),
                jurisdiction: None,
                accepted_mints: vec![],
                offers: vec![ModelOffer {
                    model: ModelId::new("m"),
                    tokenizer: TokenizerRef::UpstreamReported,
                    input: terms.clone(),
                    output: terms,
                    max_output_tokens: 4096,
                    chat_template: None,
                    cache: None,
                    compaction: None,
                }],
            },
        }
    }

    fn frag(index: usize, s: Sensitivity) -> Fragment {
        Fragment {
            index,
            text: String::new(),
            sensitivity: s,
            max_tokens: 256,
        }
    }

    fn policy(reuse: bool) -> RoutePolicy {
        RoutePolicy {
            model: ModelId::new("m"),
            max_jitter: Duration::from_secs(5),
            allow_operator_reuse: reuse,
        }
    }

    #[test]
    fn fragments_land_on_distinct_operators() {
        let mints = [
            mint("a", "op1", false),
            mint("b", "op1", false),
            mint("c", "op2", false),
            mint("d", "op3", false),
        ];
        let frags: Vec<_> = (0..3).map(|i| frag(i, Sensitivity::Bland)).collect();
        for seed in 0..50 {
            let r = route(
                &frags,
                &mints,
                &policy(false),
                &mut StdRng::seed_from_u64(seed),
            )
            .unwrap();
            let ops: HashSet<_> = r
                .iter()
                .map(|x| match &x.assignment {
                    Assignment::Remote { mint_url, .. } => mints
                        .iter()
                        .find(|m| &m.url == mint_url)
                        .unwrap()
                        .operator_key(),
                    Assignment::Local => unreachable!(),
                })
                .collect();
            assert_eq!(ops.len(), 3);
        }
    }

    #[test]
    fn specific_needs_trusted_and_local_stays_local() {
        let mints = [mint("a", "op1", false), mint("t", "op2", true)];
        let frags = [
            frag(0, Sensitivity::Specific),
            frag(1, Sensitivity::LocalOnly),
        ];
        let r = route(&frags, &mints, &policy(true), &mut StdRng::seed_from_u64(1)).unwrap();
        for x in r {
            match (x.fragment_index, x.assignment) {
                (0, Assignment::Remote { mint_url, .. }) => assert_eq!(mint_url, "t"),
                (1, Assignment::Local) => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn too_few_operators_fails_without_reuse() {
        let mints = [mint("a", "op1", false)];
        let frags = [frag(0, Sensitivity::Bland), frag(1, Sensitivity::Bland)];
        assert!(
            route(
                &frags,
                &mints,
                &policy(false),
                &mut StdRng::seed_from_u64(0)
            )
            .is_err()
        );
        assert!(route(&frags, &mints, &policy(true), &mut StdRng::seed_from_u64(0)).is_ok());
    }

    #[test]
    fn specific_fragments_get_trusted_operators_first() {
        // Two trusted operators, two specific fragments, two bland ones.
        // Greedy assignment in send order could hand both trusted mints to
        // bland fragments; constrained-first never does.
        let mints = [
            mint("t1", "op1", true),
            mint("t2", "op2", true),
            mint("u1", "op3", false),
            mint("u2", "op4", false),
        ];
        let frags = [
            frag(0, Sensitivity::Bland),
            frag(1, Sensitivity::Specific),
            frag(2, Sensitivity::Bland),
            frag(3, Sensitivity::Specific),
        ];
        let mut first_sent = HashSet::new();
        for seed in 0..100 {
            let r = route(
                &frags,
                &mints,
                &policy(false),
                &mut StdRng::seed_from_u64(seed),
            )
            .unwrap();
            first_sent.insert(r[0].fragment_index);
            for x in &r {
                if let Assignment::Remote { mint_url, .. } = &x.assignment {
                    if frags[x.fragment_index].sensitivity == Sensitivity::Specific {
                        assert!(mint_url.starts_with('t'), "seed {seed}: {r:?}");
                    } else {
                        assert!(mint_url.starts_with('u'), "seed {seed}: {r:?}");
                    }
                }
            }
        }
        // Send order is still shuffled, not sorted by sensitivity.
        assert_eq!(first_sent.len(), 4);
    }
}
