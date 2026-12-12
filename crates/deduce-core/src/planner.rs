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
    Leftovers { index: usize, leftovers: Vec<String> },
}

/// Anything that can complete a prompt on the device.
pub trait LocalModel {
    fn complete(&self, prompt: &str, max_tokens: u32) -> Result<String, String>;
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
- List every name, place, organization, date, number, and identifier in "entities".
- Each fragment must make sense alone and must not reveal why it is asked.
- Prefer general questions whose answers you can combine yourself.
- Mark a fragment "local_only" if it cannot be made safe, "specific" if it still carries something real, else "bland".
Reply with JSON only:
{"entities":[{"text":"...","kind":"person|place|organization|date|number|identifier|other"}],
 "fragments":[{"text":"...","sensitivity":"bland|specific|local_only","max_tokens":512}]}

Question:
"#;

pub struct Planner<M> {
    pub model: M,
    pub plan_max_tokens: u32,
}

impl<M: LocalModel> Planner<M> {
    pub fn new(model: M) -> Self {
        Self { model, plan_max_tokens: 1024 }
    }

    /// Decompose and scrub. Fails closed if any known entity survives.
    pub fn plan(&self, query: &str) -> Result<Plan, PlanError> {
        let raw = self
            .model
            .complete(&format!("{PLAN_PROMPT}{query}"), self.plan_max_tokens)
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
            fragments.push(Fragment { index, text, sensitivity: f.sensitivity, max_tokens: f.max_tokens });
        }
        Ok(Plan { fragments, map })
    }

    /// Restore placeholders in each answer and write the final reply.
    pub fn stitch(&self, query: &str, plan: &Plan, answers: &[(usize, String)]) -> Result<String, PlanError> {
        let mut prompt = format!(
            "Answer the question using the notes. The notes answer sub-questions.\n\nQuestion:\n{query}\n\nNotes:\n"
        );
        for (i, a) in answers {
            let q = plan.fragments.iter().find(|f| f.index == *i).map(|f| f.text.as_str()).unwrap_or("");
            prompt.push_str(&format!("- Q: {}\n  A: {}\n", plan.map.restore(q), plan.map.restore(a)));
        }
        self.model.complete(&prompt, 1024).map_err(PlanError::Model)
    }
}

/// Small models often wrap JSON in prose or code fences.
fn extract_json(s: &str) -> &str {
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
        assert_eq!(plan.fragments[0].text, "Is [PERSON_1]'s dosage of 40mg statin typical?");
        assert_eq!(plan.fragments[1].max_tokens, 256);
        assert_eq!(plan.map.restore("[PERSON_1]"), "Dr. Okafor");
    }

    #[test]
    fn bad_json_is_an_error() {
        let p = Planner::new(Canned("no plan here"));
        assert!(matches!(p.plan("x"), Err(PlanError::BadJson(_))));
    }
}
