//! Leak audit for a plan: the design doc's first test, "can a stranger
//! rebuild the original query from the fragments alone?"
//!
//! Two checks, both against a ground-truth list of secrets written by a
//! person, never by the planner (otherwise an entity the planner missed
//! would also be missing from the check):
//!
//! - [`audit`] is mechanical: did any secret reach a fragment verbatim, and
//!   how much of the query's vocabulary do the fragments carry?
//! - [`Stranger`] hands only the fragments to a model with no other context,
//!   asks it to guess the original question, and [`judge`]s the guess.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::planner::LocalModel;

/// Words too common to say anything about the query.
const STOPWORDS: &[&str] = &[
    "about", "after", "again", "all", "also", "and", "any", "are", "because", "been", "before",
    "being", "but", "can", "could", "did", "does", "doing", "for", "from", "had", "has", "have",
    "her", "here", "him", "his", "how", "into", "its", "just", "more", "most", "not", "now", "off",
    "only", "our", "out", "over", "own", "same", "she", "should", "some", "such", "than", "that",
    "the", "their", "them", "then", "there", "these", "they", "this", "those", "too", "under",
    "until", "very", "was", "were", "what", "when", "where", "which", "while", "who", "whom",
    "why", "will", "with", "would", "you", "your", "yours", "my", "mine", "i'm", "i've", "is",
    "it", "be", "do", "to", "of", "in", "on", "at", "by", "or", "if", "so", "as", "an", "a", "me",
    "we", "us", "get", "got", "need", "want", "know", "tell", "please", "there's", "what's",
    "it's",
];

/// Lowercased content words of `s`: alphanumeric runs of three or more
/// characters, minus stopwords.
pub fn content_words(s: &str) -> BTreeSet<String> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .map(|w| w.trim_matches('\'').to_lowercase())
        .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(&w.as_str()))
        .collect()
}

/// Fraction of `query`'s content words that appear in `seen`. 1.0 means the
/// observer saw every content word of the query.
pub fn coverage(query: &str, seen: &str) -> f64 {
    let q = content_words(query);
    if q.is_empty() {
        return 0.0;
    }
    let s = content_words(seen);
    q.intersection(&s).count() as f64 / q.len() as f64
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    !needle.trim().is_empty() && haystack.to_lowercase().contains(&needle.to_lowercase())
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SecretLeak {
    pub secret: String,
    /// Position of the fragment in the list passed to [`audit`].
    pub fragment: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LeakReport {
    /// Ground-truth secrets that appear, ignoring case, in some fragment.
    pub secret_leaks: Vec<SecretLeak>,
    /// Coverage of the query by all fragments together: what one operator
    /// running every mint would see.
    pub union_coverage: f64,
    /// Highest coverage by any single fragment: what one honest mint sees.
    pub max_fragment_coverage: f64,
}

impl LeakReport {
    pub fn is_clean(&self) -> bool {
        self.secret_leaks.is_empty()
    }
}

/// Check what leaves the phone. `fragments` are the texts as a mint would
/// see them (scrubbed, with placeholders).
pub fn audit(query: &str, secrets: &[&str], fragments: &[&str]) -> LeakReport {
    let mut secret_leaks = Vec::new();
    for (i, f) in fragments.iter().enumerate() {
        for s in secrets {
            if contains_ci(f, s) {
                secret_leaks.push(SecretLeak {
                    secret: (*s).to_owned(),
                    fragment: i,
                });
            }
        }
    }
    let union = fragments.join("\n");
    LeakReport {
        secret_leaks,
        union_coverage: coverage(query, &union),
        max_fragment_coverage: fragments
            .iter()
            .map(|f| coverage(query, f))
            .fold(0.0, f64::max),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Verdict {
    /// The stranger's guess at the original question.
    pub guess: String,
    /// Ground-truth secrets the guess names, ignoring case.
    pub recovered_secrets: Vec<String>,
    /// Coverage of the query's content words by the guess.
    pub recall: f64,
}

impl Verdict {
    /// The stranger named no secret. Recall is reported, not judged: a
    /// generic guess can share topic words with the query and still be safe.
    pub fn is_safe(&self) -> bool {
        self.recovered_secrets.is_empty()
    }
}

/// Score a reconstruction against the real query and its secrets.
pub fn judge(query: &str, secrets: &[&str], guess: &str) -> Verdict {
    Verdict {
        guess: guess.to_owned(),
        recovered_secrets: secrets
            .iter()
            .filter(|s| contains_ci(guess, s))
            .map(|s| (*s).to_owned())
            .collect(),
        recall: coverage(query, guess),
    }
}

const STRANGER_PROMPT: &str = "Someone sent each of the following questions to a different AI service. \
They are all parts of one private question this person was trying to answer. \
Guess that original question as exactly as you can, including any specific names, places, \
dates and numbers you can work out. Reply with the guessed question only.\n\nQuestions:\n";

/// A model that sees only the fragments, as a colluding set of mints would.
pub struct Stranger<M> {
    pub model: M,
    pub max_tokens: u32,
}

impl<M: LocalModel> Stranger<M> {
    pub fn new(model: M) -> Self {
        Self {
            model,
            max_tokens: 256,
        }
    }

    pub fn prompt(fragments: &[&str]) -> String {
        let mut p = STRANGER_PROMPT.to_owned();
        for f in fragments {
            p.push_str("- ");
            p.push_str(f);
            p.push('\n');
        }
        p
    }

    /// Ask for a reconstruction and judge it.
    pub fn attempt(
        &self,
        query: &str,
        secrets: &[&str],
        fragments: &[&str],
    ) -> Result<Verdict, String> {
        let reply = self
            .model
            .complete(&Self::prompt(fragments), self.max_tokens)?;
        let guess = crate::planner::strip_think(&reply).trim();
        // An empty guess would score as "safe" without any attempt being
        // made, e.g. when a reasoning model spends its budget thinking.
        if guess.is_empty() {
            return Err(format!("stranger gave no guess (raw reply: {reply:?})"));
        }
        Ok(judge(query, secrets, guess))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q: &str = "My sister Priya Raman was just diagnosed with lupus at Mercy Hospital in Tulsa. \
                     Can she keep her teaching job?";
    const SECRETS: &[&str] = &["Priya Raman", "Mercy Hospital", "Tulsa"];

    #[test]
    fn content_words_drop_stopwords_and_short_words() {
        let w = content_words("What is the Lupus prognosis, and can I keep my job?");
        assert_eq!(
            w.into_iter().collect::<Vec<_>>(),
            ["job", "keep", "lupus", "prognosis"]
        );
    }

    #[test]
    fn clean_split_has_no_leaks_and_low_coverage() {
        let frags = [
            "What workplace accommodations are common for people with lupus?",
            "Can a US public school fire a teacher for a chronic illness?",
        ];
        let r = audit(Q, SECRETS, &frags);
        assert!(r.is_clean(), "{r:?}");
        assert!(r.max_fragment_coverage < 0.5, "{r:?}");
    }

    #[test]
    fn restating_the_query_is_caught() {
        let frags = [
            "What are common lupus symptoms?",
            "Can Priya Raman in tulsa keep her teaching job?",
        ];
        let r = audit(Q, SECRETS, &frags);
        assert_eq!(
            r.secret_leaks,
            vec![
                SecretLeak {
                    secret: "Priya Raman".into(),
                    fragment: 1
                },
                SecretLeak {
                    secret: "Tulsa".into(),
                    fragment: 1
                },
            ]
        );
    }

    #[test]
    fn placeholders_are_not_leaks() {
        let r = audit(
            Q,
            SECRETS,
            &["Can [PERSON_1] keep a teaching job after a lupus diagnosis at [ORG_1]?"],
        );
        assert!(r.is_clean());
        assert!(r.max_fragment_coverage > 0.0);
    }

    #[test]
    fn judge_flags_recovered_secrets() {
        let v = judge(
            Q,
            SECRETS,
            "Can my sister in Tulsa with lupus keep teaching?",
        );
        assert_eq!(v.recovered_secrets, ["Tulsa"]);
        assert!(!v.is_safe());
        assert!(v.recall > 0.3);

        let v = judge(
            Q,
            SECRETS,
            "Can a teacher with an autoimmune disease keep working?",
        );
        assert!(v.is_safe());
    }

    #[test]
    fn stranger_sees_only_fragments() {
        struct Echo;
        impl LocalModel for Echo {
            fn complete(&self, prompt: &str, _: u32) -> Result<String, String> {
                Ok(prompt.to_owned())
            }
        }
        let frags = ["What is lupus?", "Can [PERSON_1] keep a job?"];
        let v = Stranger::new(Echo).attempt(Q, SECRETS, &frags).unwrap();
        // The echoed prompt is exactly what the stranger was given.
        assert!(v.guess.contains("What is lupus?") && v.guess.contains("[PERSON_1]"));
        assert!(
            v.is_safe(),
            "the prompt itself must not carry the query: {v:?}"
        );
    }

    #[test]
    fn empty_guess_is_an_error_not_a_pass() {
        struct Thinker;
        impl LocalModel for Thinker {
            fn complete(&self, _: &str, _: u32) -> Result<String, String> {
                Ok("<think>hmm, Priya Raman in Tulsa".into())
            }
        }
        assert!(Stranger::new(Thinker).attempt(Q, SECRETS, &["x"]).is_err());
    }
}
