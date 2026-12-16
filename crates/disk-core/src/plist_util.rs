//! Reading property lists: an app's `Info.plist`, launchd jobs.

use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub enum Plist {
    String(String),
    Array(Vec<Plist>),
    Dict(HashMap<String, Plist>),
    Bool(bool),
}

impl Plist {
    pub fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Plist::Dict(d) => d.get(key),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Plist::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Plist]> {
        match self {
            Plist::Array(a) => Some(a),
            _ => None,
        }
    }
}

fn from_value(v: &plist::Value) -> Plist {
    match v {
        plist::Value::String(s) => Plist::String(s.clone()),
        plist::Value::Array(a) => Plist::Array(a.iter().map(from_value).collect()),
        plist::Value::Dictionary(d) => Plist::Dict(
            d.iter()
                .map(|(k, v)| (k.to_string(), from_value(v)))
                .collect(),
        ),
        plist::Value::Boolean(b) => Plist::Bool(*b),
        _ => Plist::String(format!("{v:?}")),
    }
}

/// The top-level dictionary of a property list file.
pub fn load(path: &Path) -> Option<Plist> {
    let v: plist::Value = plist::from_file(path).ok()?;
    Some(from_value(&v))
}

/// One string value of a property list file (reads the requested key directly without
/// converting the entire plist dictionary or debug-formatting binary blobs).
pub fn string(path: &str, key: &str) -> Option<String> {
    let v: plist::Value = plist::from_file(Path::new(path)).ok()?;
    v.as_dictionary()?.get(key)?.as_string().map(String::from)
}
