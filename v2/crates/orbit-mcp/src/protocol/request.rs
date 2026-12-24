//! Decode JSON with v1's nesting bound. serde_json::Value alone silently keeps
//! the last duplicate key, which would make request validation ambiguous.
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Deserializer, Map, Value};
use std::fmt;

pub fn parse(bytes: &[u8]) -> serde_json::Result<Value> {
    let mut de = Deserializer::from_slice(bytes);
    let value = Depth(0).deserialize(&mut de)?;
    de.end()?;
    Ok(value)
}

#[derive(Clone, Copy)]
struct Depth(u8);

impl Depth {
    fn next<E: de::Error>(self) -> Result<Self, E> {
        if self.0 >= 32 {
            return Err(E::custom("Excessive JSON nesting"));
        }
        Ok(Self(self.0 + 1))
    }
}

impl<'de> DeserializeSeed<'de> for Depth {
    type Value = Value;
    fn deserialize<D: de::Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Depth {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
        let child = self.next()?;
        let mut object = Map::new();
        let mut duplicate = false;
        while let Some(key) = map.next_key::<String>()? {
            duplicate |= object.insert(key, map.next_value_seed(child)?).is_some();
        }
        // Reject at the appropriate RPC layer: request, params or arguments.
        Ok(if duplicate {
            Value::Null
        } else {
            Value::Object(object)
        })
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Value, S::Error> {
        let child = self.next()?;
        while seq.next_element_seed(child)?.is_some() {}
        // No field in this protocol consumes array elements, including batches.
        Ok(Value::Array(Vec::new()))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
}
