//! Placeholder substitution and the leftover check.
//!
//! The local model finds entities; this module does the mechanical part:
//! replace each one with a stable placeholder, restore them in answers, and
//! check that nothing identifying slipped through. The leftover check is a
//! floor, not a guarantee: it only catches entities the model already found.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Person,
    Place,
    Organization,
    Date,
    Number,
    Identifier,
    /// Also catches kinds a small model invents (or a copied
    /// `"person|place|..."`): the entity's text is what gets scrubbed, so
    /// an unknown kind must not throw the whole plan away.
    #[default]
    #[serde(other)]
    Other,
}

impl EntityKind {
    fn tag(self) -> &'static str {
        match self {
            EntityKind::Person => "PERSON",
            EntityKind::Place => "PLACE",
            EntityKind::Organization => "ORG",
            EntityKind::Date => "DATE",
            EntityKind::Number => "NUMBER",
            EntityKind::Identifier => "ID",
            EntityKind::Other => "THING",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entity {
    pub text: String,
    #[serde(default)]
    pub kind: EntityKind,
}

/// Two-way map between real values and placeholders like `[PERSON_1]`.
/// Lives only on the phone.
#[derive(Debug, Default, Clone)]
pub struct PlaceholderMap {
    by_value: BTreeMap<String, String>,
    by_placeholder: BTreeMap<String, String>,
    counters: BTreeMap<EntityKind, usize>,
}

impl PlaceholderMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Placeholder for an entity, creating one on first sight.
    pub fn placeholder(&mut self, entity: &Entity) -> String {
        if let Some(p) = self.by_value.get(&entity.text) {
            return p.clone();
        }
        let n = self.counters.entry(entity.kind).or_insert(0);
        *n += 1;
        let p = format!("[{}_{}]", entity.kind.tag(), n);
        self.by_value.insert(entity.text.clone(), p.clone());
        self.by_placeholder.insert(p.clone(), entity.text.clone());
        p
    }

    /// Replace every entity in `text`, in one left-to-right pass.
    ///
    /// - Longer entities win at each position, so "Ann Lee" is not split by
    ///   a separate "Ann".
    /// - Matching ignores ASCII case, so "tulsa" is caught when the model
    ///   listed "Tulsa"; the placeholder restores the listed spelling.
    /// - Placeholders already written are never rescanned, so an entity
    ///   such as "1" cannot corrupt `[PERSON_1]`.
    pub fn scrub(&mut self, text: &str, entities: &[Entity]) -> String {
        let mut sorted: Vec<&Entity> = entities
            .iter()
            .filter(|e| !e.text.trim().is_empty())
            .collect();
        sorted.sort_by_key(|e| std::cmp::Reverse(e.text.len()));
        // Assign placeholders in the order entities were listed, so numbering
        // does not depend on where they first appear in a fragment.
        for e in entities.iter().filter(|e| !e.text.trim().is_empty()) {
            self.placeholder(e);
        }

        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        'scan: while i < bytes.len() {
            if text.is_char_boundary(i) {
                for e in &sorted {
                    let n = e.text.len();
                    if i + n <= bytes.len()
                        && text.is_char_boundary(i + n)
                        && bytes[i..i + n].eq_ignore_ascii_case(e.text.as_bytes())
                    {
                        out.push_str(&self.placeholder(e));
                        i += n;
                        continue 'scan;
                    }
                }
            }
            let ch = text[i..].chars().next().expect("i is a char boundary here");
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    /// Put real values back into a hosted model's answer.
    pub fn restore(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (p, v) in &self.by_placeholder {
            out = out.replace(p, v);
        }
        out
    }

    /// Known values that still appear in `text`, ignoring case.
    pub fn leftovers(&self, text: &str) -> Vec<String> {
        let lower = text.to_lowercase();
        self.by_value
            .keys()
            .filter(|v| lower.contains(&v.to_lowercase()))
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.by_value.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_value.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ent(text: &str, kind: EntityKind) -> Entity {
        Entity {
            text: text.into(),
            kind,
        }
    }

    #[test]
    fn scrub_and_restore_round_trip() {
        let mut m = PlaceholderMap::new();
        let ents = [
            ent("Ann Lee", EntityKind::Person),
            ent("Ann", EntityKind::Person),
            ent("Tulsa", EntityKind::Place),
        ];
        let s = m.scrub("Ann Lee moved to Tulsa. Ann likes it.", &ents);
        assert_eq!(s, "[PERSON_1] moved to [PLACE_1]. [PERSON_2] likes it.");
        assert!(m.leftovers(&s).is_empty());
        assert_eq!(
            m.restore("Say hi to [PERSON_1] in [PLACE_1]"),
            "Say hi to Ann Lee in Tulsa"
        );
    }

    #[test]
    fn same_value_same_placeholder() {
        let mut m = PlaceholderMap::new();
        let e = ent("Acme", EntityKind::Organization);
        assert_eq!(m.placeholder(&e), m.placeholder(&e));
        assert_eq!(m.len(), 1);
    }

    #[test]
    fn leftovers_catch_case_variants() {
        let mut m = PlaceholderMap::new();
        m.scrub("Tulsa", &[ent("Tulsa", EntityKind::Place)]);
        assert_eq!(m.leftovers("weather in TULSA"), vec!["Tulsa".to_string()]);
    }

    #[test]
    fn short_entities_do_not_corrupt_placeholders() {
        let mut m = PlaceholderMap::new();
        let ents = [
            ent("Ann", EntityKind::Person),
            ent("1", EntityKind::Number),
            ent("2", EntityKind::Number),
        ];
        let s = m.scrub("Ann took 1 pill, then 2.", &ents);
        assert_eq!(s, "[PERSON_1] took [NUMBER_1] pill, then [NUMBER_2].");
        assert_eq!(m.restore(&s), "Ann took 1 pill, then 2.");
    }

    #[test]
    fn scrub_ignores_ascii_case() {
        let mut m = PlaceholderMap::new();
        let s = m.scrub(
            "flights to TULSA or tulsa",
            &[ent("Tulsa", EntityKind::Place)],
        );
        assert_eq!(s, "flights to [PLACE_1] or [PLACE_1]");
        assert_eq!(m.restore(&s), "flights to Tulsa or Tulsa");
    }

    #[test]
    fn scrub_handles_multibyte_text() {
        let mut m = PlaceholderMap::new();
        let s = m.scrub(
            "Zoë lives in Zürich — près de Zoë",
            &[
                ent("Zoë", EntityKind::Person),
                ent("Zürich", EntityKind::Place),
            ],
        );
        assert_eq!(s, "[PERSON_1] lives in [PLACE_1] — près de [PERSON_1]");
    }

    #[test]
    fn numbering_follows_listing_order() {
        let mut m = PlaceholderMap::new();
        let ents = [ent("Bo", EntityKind::Person), ent("Al", EntityKind::Person)];
        assert_eq!(m.scrub("Al met Bo", &ents), "[PERSON_2] met [PERSON_1]");
    }

    #[test]
    fn blank_entities_are_ignored() {
        let mut m = PlaceholderMap::new();
        assert_eq!(
            m.scrub(
                "a b",
                &[ent(" ", EntityKind::Other), ent("", EntityKind::Other)]
            ),
            "a b"
        );
        assert!(m.is_empty());
    }
}
