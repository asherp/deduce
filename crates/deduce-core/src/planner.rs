//! The local model's two jobs: split the query, then stitch the answers.
//!
//! The model is asked for JSON so its output can be checked mechanically.
//! Prompts here are first drafts; tuning them is the first real experiment
//! ("can a stranger rebuild the query from the fragments?").

use serde::Deserialize;
use thiserror::Error;

use crate::fragment::{Fragment, Sensitivity};
use crate::scrub::{Entity, PlaceholderMap};

#[derive(Debug, Error)]
pub enum PlanError {
    #[error("local model failed: {0}")]
    Model(String),
    #[error("local model returned invalid plan JSON: {0}")]
    BadJson(#[from] serde_json::Error),
    #[error("fragment {index} still contains {leftovers:?} after scrubbing")]
    Leftovers {
        index: usize,
        leftovers: Vec<String>,
    },
}

/// Anything that can complete a prompt on the device.
pub trait LocalModel {
    fn complete(&self, prompt: &str, max_tokens: u32) -> Result<String, String>;

    /// Like [`complete`](Self::complete), but the output must match a GBNF
    /// grammar. Models that cannot constrain sampling ignore the grammar;
    /// callers still parse and check the output.
    fn complete_with_grammar(
        &self,
        prompt: &str,
        max_tokens: u32,
        grammar: &str,
    ) -> Result<String, String> {
        let _ = grammar;
        self.complete(prompt, max_tokens)
    }
}

/// Lets one loaded model serve as both planner and stranger.
impl<T: LocalModel + ?Sized> LocalModel for &T {
    fn complete(&self, prompt: &str, max_tokens: u32) -> Result<String, String> {
        (**self).complete(prompt, max_tokens)
    }
    fn complete_with_grammar(
        &self,
        prompt: &str,
        max_tokens: u32,
        grammar: &str,
    ) -> Result<String, String> {
        (**self).complete_with_grammar(prompt, max_tokens, grammar)
    }
}

/// Lets the app share one loaded model between threads.
impl<T: LocalModel + ?Sized> LocalModel for std::sync::Arc<T> {
    fn complete(&self, prompt: &str, max_tokens: u32) -> Result<String, String> {
        (**self).complete(prompt, max_tokens)
    }
    fn complete_with_grammar(
        &self,
        prompt: &str,
        max_tokens: u32,
        grammar: &str,
    ) -> Result<String, String> {
        (**self).complete_with_grammar(prompt, max_tokens, grammar)
    }
}

/// Shape the planner asks the local model to emit.
#[derive(Debug, Deserialize)]
struct RawPlan {
    entities: Vec<Entity>,
    fragments: Vec<RawFragment>,
}

#[derive(Debug, Deserialize)]
struct RawFragment {
    text: String,
    sensitivity: Sensitivity,
    #[serde(default = "default_max_tokens")]
    max_tokens: u32,
}

fn default_max_tokens() -> u32 {
    512
}

/// A scrubbed plan, ready to route. The map stays on the phone.
#[derive(Debug)]
pub struct Plan {
    pub fragments: Vec<Fragment>,
    pub map: PlaceholderMap,
}

const PLAN_PROMPT: &str = r#"You split a private question into smaller questions that can each be sent to a stranger.
Rules:
- List every name, place, organization, date, number, and identifier in "entities". Each "kind" is one of: person, place, organization, date, number, identifier, other.
- Write two to four fragments. Each must be about the user's question, make sense alone, and not reveal why it is asked.
- Prefer general questions whose answers you can combine yourself.
- Each "sensitivity" is one of: "local_only" if the fragment cannot be made safe, "specific" if it still carries something real, else "bland".
Reply with JSON only.

Example question:
My landlord Greg Hall kept my $1,200 deposit after I moved out of 14 Elm St in Boise in May. Can he do that?
Example reply:
{"entities":[{"text":"Greg Hall","kind":"person"},{"text":"$1,200","kind":"number"},{"text":"14 Elm St","kind":"identifier"},{"text":"Boise","kind":"place"},{"text":"May","kind":"date"}],
 "fragments":[{"text":"In the US, when may a landlord keep a tenant's security deposit?","sensitivity":"bland","max_tokens":512},
  {"text":"How long does a landlord have to return a security deposit after move-out?","sensitivity":"bland","max_tokens":512},
  {"text":"What can a tenant do if a landlord keeps a deposit without explanation?","sensitivity":"bland","max_tokens":512}]}

Now the user's question. Do not reuse the example's fragments.
Question:
"#;

/// GBNF for the plan JSON. Small models otherwise write keys without
/// quotes, drop colons, or repeat list items until they run out of tokens
/// (all seen with Gemma 3 4B). Lists are bounded for the same reason.
pub const PLAN_GRAMMAR: &str = r#"
root ::= "{" ws "\"entities\":" ws "[" ws ( entity ( ws "," ws entity ){0,19} )? ws "]" ws "," ws "\"fragments\":" ws "[" ws fragment ( ws "," ws fragment ){0,7} ws "]" ws "}"
entity ::= "{" ws "\"text\":" ws str ws "," ws "\"kind\":" ws kind ws "}"
kind ::= "\"person\"" | "\"place\"" | "\"organization\"" | "\"date\"" | "\"number\"" | "\"identifier\"" | "\"other\""
fragment ::= "{" ws "\"text\":" ws str ws "," ws "\"sensitivity\":" ws sens ws "," ws "\"max_tokens\":" ws num ws "}"
sens ::= "\"bland\"" | "\"specific\"" | "\"local_only\""
num ::= [1-9] [0-9]{0,3}
str ::= "\"" ( [^"\\\x00-\x1F] | "\\" ["\\/bfnrt] )+ "\""
ws ::= [ \t\n]{0,2}
"#;

pub struct Planner<M> {
    pub model: M,
    pub plan_max_tokens: u32,
}

impl<M: LocalModel> Planner<M> {
    pub fn new(model: M) -> Self {
        Self {
            model,
            plan_max_tokens: 1024,
        }
    }

    /// Decompose and scrub. Fails closed if any known entity survives.
    pub fn plan(&self, query: &str) -> Result<Plan, PlanError> {
        let raw = self
            .model
            .complete_with_grammar(
                &format!("{PLAN_PROMPT}{query}"),
                self.plan_max_tokens,
                PLAN_GRAMMAR,
            )
            .map_err(PlanError::Model)?;
        let raw: RawPlan = serde_json::from_str(extract_json(&raw))?;

        let mut map = PlaceholderMap::new();
        let mut fragments = Vec::with_capacity(raw.fragments.len());
        for (index, f) in raw.fragments.into_iter().enumerate() {
            let text = map.scrub(&f.text, &raw.entities);
            let leftovers = map.leftovers(&text);
            if !leftovers.is_empty() {
                return Err(PlanError::Leftovers { index, leftovers });
            }
            fragments.push(Fragment {
                index,
                text,
                sensitivity: f.sensitivity,
                max_tokens: f.max_tokens,
            });
        }
        Ok(Plan { fragments, map })
    }

    /// Restore placeholders in each answer and write the final reply.
    pub fn stitch(
        &self,
        query: &str,
        plan: &Plan,
        answers: &[(usize, String)],
    ) -> Result<String, PlanError> {
        let mut prompt = format!(
            "Answer the question using the notes. The notes answer sub-questions.\n\nQuestion:\n{query}\n\nNotes:\n"
        );
        for (i, a) in answers {
            let q = plan
                .fragments
                .iter()
                .find(|f| f.index == *i)
                .map(|f| f.text.as_str())
                .unwrap_or("");
            prompt.push_str(&format!(
                "- Q: {}\n  A: {}\n",
                plan.map.restore(q),
                plan.map.restore(a)
            ));
        }
        let reply = self
            .model
            .complete(&prompt, 1024)
            .map_err(PlanError::Model)?;
        Ok(strip_think(&reply).trim().to_owned())
    }
}

/// Drop a reasoning block such as Qwen3's `<think>...</think>`, which can
/// itself contain braces. An unclosed block means the model ran out of
/// tokens while thinking, so nothing after it is usable.
pub fn strip_think(s: &str) -> &str {
    match (s.find("<think>"), s.find("</think>")) {
        (_, Some(end)) => &s[end + "</think>".len()..],
        (Some(_), None) => "",
        (None, None) => s,
    }
}

/// Small models often wrap JSON in prose or code fences.
fn extract_json(s: &str) -> &str {
    let s = strip_think(s);
    match (s.find('{'), s.rfind('}')) {
        (Some(a), Some(b)) if b > a => &s[a..=b],
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Canned(&'static str);
    impl LocalModel for Canned {
        fn complete(&self, _: &str, _: u32) -> Result<String, String> {
            Ok(self.0.to_string())
        }
    }

    #[test]
    fn plan_scrubs_fragments() {
        let p = Planner::new(Canned(
            r#"Sure! ```json
            {"entities":[{"text":"Dr. Okafor","kind":"person"}],
             "fragments":[{"text":"Is Dr. Okafor's dosage of 40mg statin typical?","sensitivity":"specific"},
                          {"text":"What are common statin side effects?","sensitivity":"bland","max_tokens":256}]}
            ```"#,
        ));
        let plan = p.plan("...").unwrap();
        assert_eq!(plan.fragments.len(), 2);
        assert_eq!(
            plan.fragments[0].text,
            "Is [PERSON_1]'s dosage of 40mg statin typical?"
        );
        assert_eq!(plan.fragments[1].max_tokens, 256);
        assert_eq!(plan.map.restore("[PERSON_1]"), "Dr. Okafor");
    }

    #[test]
    fn unknown_entity_kind_is_other() {
        // Gemma 3 1B copies the old prompt's "person|place|..." literally.
        let p = Planner::new(Canned(
            r#"{"entities":[{"text":"Tulsa","kind":"person|place|other"},{"text":"Ann"}],
                "fragments":[{"text":"Is Ann in Tulsa?","sensitivity":"specific"}]}"#,
        ));
        let plan = p.plan("x").unwrap();
        assert_eq!(plan.fragments[0].text, "Is [THING_2] in [THING_1]?");
    }

    #[test]
    fn bad_json_is_an_error() {
        let p = Planner::new(Canned("no plan here"));
        assert!(matches!(p.plan("x"), Err(PlanError::BadJson(_))));
    }

    #[test]
    fn think_blocks_are_ignored() {
        let p = Planner::new(Canned(
            r#"<think>I need {"entities": ...} with braces</think>
            {"entities":[],"fragments":[{"text":"What is a statin?","sensitivity":"bland"}]}"#,
        ));
        let plan = p.plan("x").unwrap();
        assert_eq!(plan.fragments[0].text, "What is a statin?");
    }

    #[test]
    fn unfinished_think_is_bad_json() {
        let p = Planner::new(Canned("<think>still going {"));
        assert!(matches!(p.plan("x"), Err(PlanError::BadJson(_))));
    }

    #[test]
    fn non_ascii_case_variant_fails_closed() {
        // The scrubber only folds ASCII case, so "ZOË" is not replaced; the
        // leftover check folds full Unicode case and stops the plan.
        let p = Planner::new(Canned(
            r#"{"entities":[{"text":"Zoë","kind":"person"}],
                "fragments":[{"text":"Is ZOË eligible?","sensitivity":"specific"}]}"#,
        ));
        match p.plan("x") {
            Err(PlanError::Leftovers {
                index: 0,
                leftovers,
            }) => assert_eq!(leftovers, ["Zoë"]),
            other => panic!("expected leftovers, got {other:?}"),
        }
    }

    #[test]
    fn placeholders_are_shared_across_fragments() {
        let p = Planner::new(Canned(
            r#"{"entities":[{"text":"Acme Corp","kind":"organization"},{"text":"Boise","kind":"place"}],
                "fragments":[{"text":"Is Acme Corp hiring?","sensitivity":"specific"},
                             {"text":"Does acme corp have an office in Boise?","sensitivity":"specific"}]}"#,
        ));
        let plan = p.plan("x").unwrap();
        assert_eq!(plan.fragments[0].text, "Is [ORG_1] hiring?");
        assert_eq!(
            plan.fragments[1].text,
            "Does [ORG_1] have an office in [PLACE_1]?"
        );
        assert_eq!(
            plan.fragments.iter().map(|f| f.index).collect::<Vec<_>>(),
            [0, 1]
        );
    }

    /// Records every prompt and replies from a script.
    struct Scripted {
        replies: std::cell::RefCell<Vec<&'static str>>,
        prompts: std::cell::RefCell<Vec<String>>,
    }
    impl LocalModel for Scripted {
        fn complete(&self, prompt: &str, _: u32) -> Result<String, String> {
            self.prompts.borrow_mut().push(prompt.to_owned());
            Ok(self.replies.borrow_mut().remove(0).to_owned())
        }
    }

    #[test]
    fn stitch_restores_placeholders_locally() {
        let model = Scripted {
            replies: std::cell::RefCell::new(vec![
                r#"{"entities":[{"text":"Dr. Okafor","kind":"person"}],
                    "fragments":[{"text":"Is Dr. Okafor's 40mg dose typical?","sensitivity":"specific"}]}"#,
                "<think>ok</think> Yes, Dr. Okafor's dose is typical.",
            ]),
            prompts: Default::default(),
        };
        let p = Planner::new(model);
        let query = "Is Dr. Okafor's 40mg dose typical?";
        let plan = p.plan(query).unwrap();
        let answer = p
            .stitch(
                query,
                &plan,
                &[(0, "Yes, [PERSON_1]'s dose is in the usual range.".into())],
            )
            .unwrap();
        assert_eq!(answer, "Yes, Dr. Okafor's dose is typical.");

        let prompts = p.model.prompts.borrow();
        let stitch_prompt = &prompts[1];
        assert!(stitch_prompt.contains("A: Yes, Dr. Okafor's dose is in the usual range."));
        assert!(
            !stitch_prompt.contains("[PERSON_1]"),
            "stitcher should see real values: {stitch_prompt}"
        );
    }
}
