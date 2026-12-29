//! Turns the merged settings into the settings type of a program.
//!
//! This is a serde deserializer of its own for three reasons: text from the
//! environment has no type, an error must name the setting but never show its
//! value, and an unknown name is an error in the file but not in the environment.

use std::fmt;

use serde::de::{self, DeserializeSeed, Deserializer, Expected, MapAccess, Unexpected, Visitor};
use serde::forward_to_deserialize_any;
use serde_json::{Map, Value, map};

/// A value with the environment variables that replace parts of it.
pub(crate) struct Setting {
    value: Value,
    overrides: Vec<Override>,
}

/// The path of a setting, such as `["server", "port"]`, and its new text.
pub(crate) type Override = (Vec<String>, String);

impl Setting {
    /// Later overrides win. One whose first name is not a field of the target is
    /// ignored, because the programs share the `HEARTH_` prefix.
    pub(crate) fn new(value: Value, overrides: Vec<Override>) -> Self {
        Self { value, overrides }
    }

    fn into_map(self) -> Result<Map<String, Value>, Problem> {
        match self.value {
            Value::Object(settings) => Ok(settings),
            _ => Err(Problem::new("expected a group of settings")),
        }
    }
}

impl From<Value> for Setting {
    fn from(value: Value) -> Self {
        Self::new(value, Vec::new())
    }
}

/// Puts text at a path. A value on the way that is not a group becomes a list. No setting
/// is a list, so this gives an error at the place where the names are known.
fn replace(target: &mut Value, path: &[String], text: String) {
    let Some((name, path)) = path.split_first() else {
        *target = Value::String(text);
        return;
    };
    if target.is_null() {
        *target = Value::Object(Map::new());
    }
    match target {
        Value::Object(settings) => {
            replace(settings.entry(name).or_insert(Value::Null), path, text);
        }
        _ => *target = Value::Array(Vec::new()),
    }
}

/// Reads numbers and booleans from a typed value or from text.
macro_rules! parse {
    ($($type:ident $deserialize:ident $visit:ident $expected:expr;)*) => {$(
        fn $deserialize<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Problem> {
            let text = match self.value {
                Value::String(text) => text,
                Value::Number(number) => number.to_string(),
                Value::Bool(value) => value.to_string(),
                _ => String::new(),
            };
            match text.trim().parse::<$type>() {
                Ok(value) => visitor.$visit(value),
                Err(_) => Err(Problem::new($expected)),
            }
        }
    )*};
}

fn whole_number(min: impl fmt::Display, max: impl fmt::Display) -> String {
    format!("expected a whole number from {min} to {max}")
}

impl<'de> Deserializer<'de> for Setting {
    type Error = Problem;

    parse! {
        bool deserialize_bool visit_bool "expected true or false";
        i8 deserialize_i8 visit_i8 whole_number(i8::MIN, i8::MAX);
        i16 deserialize_i16 visit_i16 whole_number(i16::MIN, i16::MAX);
        i32 deserialize_i32 visit_i32 whole_number(i32::MIN, i32::MAX);
        i64 deserialize_i64 visit_i64 whole_number(i64::MIN, i64::MAX);
        u8 deserialize_u8 visit_u8 whole_number(u8::MIN, u8::MAX);
        u16 deserialize_u16 visit_u16 whole_number(u16::MIN, u16::MAX);
        u32 deserialize_u32 visit_u32 whole_number(u32::MIN, u32::MAX);
        u64 deserialize_u64 visit_u64 whole_number(u64::MIN, u64::MAX);
        f32 deserialize_f32 visit_f32 "expected a number";
        f64 deserialize_f64 visit_f64 "expected a number";
    }

    fn deserialize_struct<V: Visitor<'de>>(
        mut self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Problem> {
        for (path, text) in std::mem::take(&mut self.overrides) {
            if fields.contains(&path[0].as_str()) {
                replace(&mut self.value, &path, text);
            }
        }
        let settings = self.into_map()?;
        if settings.keys().any(|name| !fields.contains(&name.as_str())) {
            // The unknown name can be a key or a token in the wrong place.
            let possible = fields.join(", ");
            return Err(Problem::new(format!(
                "unknown setting, possible are {possible}"
            )));
        }
        visitor.visit_map(Settings::new(settings, true))
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Problem> {
        let settings = self.into_map()?;
        if !settings.values().all(Value::is_object) {
            // Here too, the name can be a key or a token.
            return Err(Problem::new("expected a group of settings for each name"));
        }
        visitor.visit_map(Settings::new(settings, false))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Problem> {
        match self.value {
            Value::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Problem> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Problem> {
        match self.value {
            Value::String(text) => visitor.visit_string(text),
            Value::Object(settings) => visitor.visit_map(Settings::new(settings, false)),
            Value::Array(_) => Err(Problem::new("a list or a group is not possible here")),
            // The message of serde_json shows the value.
            scalar => scalar.deserialize_any(visitor).map_err(|_| {
                Problem::new("expected text; a text that looks like a number needs quotes")
            }),
        }
    }

    forward_to_deserialize_any! {
        i128 u128 char str string bytes byte_buf unit unit_struct seq tuple
        tuple_struct enum identifier ignored_any
    }
}

/// The entries of one group.
struct Settings {
    entries: map::IntoIter,
    next: Option<(String, Value)>,
    /// Whether the names are fields of the settings type. The user chooses the others, and a
    /// key or a token can stand there by mistake, so an error does not show them.
    known: bool,
}

impl Settings {
    fn new(settings: Map<String, Value>, known: bool) -> Self {
        Self {
            entries: settings.into_iter(),
            next: None,
            known,
        }
    }

    fn shown<'a>(&self, name: &'a str) -> &'a str {
        if self.known { name } else { "<name>" }
    }
}

impl<'de> MapAccess<'de> for Settings {
    type Error = Problem;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Problem> {
        self.next = self.entries.next();
        let Some((name, _)) = &self.next else {
            return Ok(None);
        };
        let key = Setting::from(Value::String(name.clone()));
        seed.deserialize(key)
            .map(Some)
            .map_err(|problem| problem.inside(self.shown(name)))
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Problem> {
        let (name, value) = self.next.take().expect("serde asks for the key first");
        seed.deserialize(Setting::from(value))
            .map_err(|problem| problem.inside(self.shown(&name)))
    }
}

/// What is wrong with which setting. It contains only names of the settings type, and
/// never a value.
#[derive(Debug)]
pub(crate) struct Problem {
    setting: String,
    message: String,
}

impl Problem {
    fn new(message: impl Into<String>) -> Self {
        Self {
            setting: String::new(),
            message: message.into(),
        }
    }

    /// Puts the name of a setting or a group in front.
    fn inside(mut self, group: &str) -> Self {
        self.setting = if self.setting.is_empty() {
            group.to_owned()
        } else {
            format!("{group}.{}", self.setting)
        };
        self
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.setting.is_empty() {
            write!(f, "{}: ", self.setting)?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for Problem {}

impl de::Error for Problem {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::new(message.to_string())
    }

    // The default messages of these three show the value.
    fn invalid_type(_: Unexpected<'_>, expected: &dyn Expected) -> Self {
        Self::new(format!("expected {expected}"))
    }

    fn invalid_value(_: Unexpected<'_>, expected: &dyn Expected) -> Self {
        Self::new(format!("expected {expected}"))
    }

    fn unknown_variant(_: &str, expected: &'static [&'static str]) -> Self {
        Self::new(format!("expected one of: {}", expected.join(", ")))
    }

    fn missing_field(field: &'static str) -> Self {
        Self::new("this setting is missing").inside(field)
    }
}
