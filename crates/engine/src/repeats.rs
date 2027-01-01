//! Names used twice in a pipeline file (ARCHITECTURE.md §4.1). `serde` keeps
//! the last of two equal names in a map and drops the first, so a step
//! copied and not renamed would be lost without a word.

use std::collections::HashSet;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};

/// Fails if any object in the JSON `text` uses a name twice. The error says
/// where; text that is not JSON fails too.
pub fn check(text: &[u8]) -> Result<(), serde_json::Error> {
    let mut json = serde_json::Deserializer::from_slice(text);
    Value {
        at: &mut String::new(),
    }
    .deserialize(&mut json)
}

/// Any value, read only for its names.
struct Value<'a> {
    /// Where it is, such as `steps.trim.params`; empty for the whole file.
    at: &'a mut String,
}

impl<'de> DeserializeSeed<'de> for Value<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Value<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut seen = HashSet::new();
        let here = self.at.len();
        while let Some(name) = map.next_key::<String>()? {
            if seen.contains(&name) {
                let place = match self.at.as_str() {
                    "" => "the file".to_owned(),
                    at => format!("{at:?}"),
                };
                return Err(A::Error::custom(format_args!(
                    "{name:?} is there twice in {place}, the second time"
                )));
            }
            if here > 0 {
                self.at.push('.');
            }
            self.at.push_str(&name);
            map.next_value_seed(Value { at: self.at })?;
            self.at.truncate(here);
            seen.insert(name);
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<(), A::Error> {
        let here = self.at.len();
        for i in 0.. {
            self.at.push_str(&format!("[{i}]"));
            let more = list.next_element_seed(Value { at: self.at })?;
            self.at.truncate(here);
            if more.is_none() {
                break;
            }
        }
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}
