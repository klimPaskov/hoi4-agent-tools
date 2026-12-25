//! A compact JSON value for the event graph.
//!
//! New in the port; adapted from no TypeScript file. The event graph holds hundreds of thousands
//! of small records (nodes, edges, locations, provenance), and `serde_json::Value` spends 640 bytes
//! on every object because its map is a `BTreeMap` with room for eleven entries. On Chaos Redux
//! that made the fragments alone about ten times the size of their JSON and the build ran past
//! 6 GB. This type has the same shape and the same API surface the crate used, with three changes
//! that matter for memory:
//!
//! - an object is a vector of `(Key, Value)` sorted by key bytes (the same iteration order as the
//!   `BTreeMap` it replaces, so every output is unchanged), sized to its entries;
//! - an object key is an interned `Arc<str>`, so the key `"offset"` exists once, not once per
//!   location;
//! - a `Value` is 32 bytes.
//!
//! `Value` serializes and deserializes with serde, so it crosses the wire exactly as before, and
//! [`to_json`] and [`from_json`] convert to and from `serde_json::Value` at the edges that still
//! use it (the operation headers and the canonical hash of `hoi4-core`).

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::{Deref, Index, IndexMut};
use std::sync::{Arc, OnceLock, RwLock};

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{self, Serialize, SerializeMap, SerializeSeq, Serializer};

pub use serde_json::Number;

// ---------------------------------------------------------------------------------------------
// Keys
// ---------------------------------------------------------------------------------------------

fn global_keys() -> &'static RwLock<HashSet<Arc<str>>> {
    static KEYS: OnceLock<RwLock<HashSet<Arc<str>>>> = OnceLock::new();
    KEYS.get_or_init(|| RwLock::new(HashSet::new()))
}

thread_local! {
    static LOCAL_KEYS: RefCell<HashMap<Box<str>, Arc<str>>> = RefCell::new(HashMap::new());
}

/// Longest key that is shared between records. A longer key (a file path used as a map key, say)
/// is stored once per record that holds it and never enters the shared table.
const INTERN_MAX_BYTES: usize = 64;

fn intern(text: &str) -> Arc<str> {
    if text.len() > INTERN_MAX_BYTES {
        return Arc::from(text);
    }
    if let Some(found) = LOCAL_KEYS.with(|local| local.borrow().get(text).cloned()) {
        return found;
    }
    let shared = {
        let read = global_keys().read().unwrap_or_else(|poisoned| poisoned.into_inner());
        read.get(text).cloned()
    };
    let shared = match shared {
        Some(found) => found,
        None => {
            let mut write = global_keys().write().unwrap_or_else(|poisoned| poisoned.into_inner());
            match write.get(text) {
                Some(found) => found.clone(),
                None => {
                    let created: Arc<str> = Arc::from(text);
                    write.insert(created.clone());
                    created
                }
            }
        }
    };
    LOCAL_KEYS.with(|local| local.borrow_mut().insert(text.into(), shared.clone()));
    shared
}

/// An object key: a shared, immutable string.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(Arc<str>);

impl Key {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for Key {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for Key {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for Key {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for Key {
    fn from(text: &str) -> Self {
        Key(intern(text))
    }
}

impl From<String> for Key {
    fn from(text: String) -> Self {
        Key(intern(&text))
    }
}

impl From<&String> for Key {
    fn from(text: &String) -> Self {
        Key(intern(text))
    }
}

impl From<&Key> for Key {
    fn from(key: &Key) -> Self {
        key.clone()
    }
}

impl PartialEq<str> for Key {
    fn eq(&self, other: &str) -> bool {
        &*self.0 == other
    }
}

impl PartialEq<&str> for Key {
    fn eq(&self, other: &&str) -> bool {
        &*self.0 == *other
    }
}

impl PartialEq<String> for Key {
    fn eq(&self, other: &String) -> bool {
        &*self.0 == other.as_str()
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&*self.0, f)
    }
}

impl Serialize for Key {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

// ---------------------------------------------------------------------------------------------
// Map
// ---------------------------------------------------------------------------------------------

/// A JSON object: entries sorted by key bytes, as `serde_json::Map` iterates them.
#[derive(Clone, Default, PartialEq)]
pub struct Map {
    entries: Vec<(Key, Value)>,
}

impl Map {
    pub fn new() -> Self {
        Map { entries: Vec::new() }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Map { entries: Vec::with_capacity(capacity) }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn position(&self, key: &str) -> Result<usize, usize> {
        // Records are built mostly in key order or with a handful of keys: look at the end first.
        match self.entries.last() {
            None => Err(0),
            Some((last, _)) => match last.as_str().cmp(key) {
                std::cmp::Ordering::Less => Err(self.entries.len()),
                std::cmp::Ordering::Equal => Ok(self.entries.len() - 1),
                std::cmp::Ordering::Greater => self.entries.binary_search_by(|(candidate, _)| candidate.as_str().cmp(key)),
            },
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.position(key).ok().map(|index| &self.entries[index].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        match self.position(key) {
            Ok(index) => Some(&mut self.entries[index].1),
            Err(_) => None,
        }
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.position(key).is_ok()
    }

    pub fn insert(&mut self, key: Key, value: Value) -> Option<Value> {
        match self.position(key.as_str()) {
            Ok(index) => Some(std::mem::replace(&mut self.entries[index].1, value)),
            Err(index) => {
                self.entries.insert(index, (key, value));
                None
            }
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.position(key).ok().map(|index| self.entries.remove(index).1)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&Key, &Value)> + ExactSizeIterator {
        self.entries.iter().map(|(key, value)| (key, value))
    }

    pub fn iter_mut(&mut self) -> impl DoubleEndedIterator<Item = (&Key, &mut Value)> + ExactSizeIterator {
        self.entries.iter_mut().map(|(key, value)| (&*key, value))
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &Key> + ExactSizeIterator {
        self.entries.iter().map(|(key, _)| key)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &Value> + ExactSizeIterator {
        self.entries.iter().map(|(_, value)| value)
    }

    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut Value> + ExactSizeIterator {
        self.entries.iter_mut().map(|(_, value)| value)
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&Key, &mut Value) -> bool) {
        self.entries.retain_mut(|(key, value)| keep(key, value));
    }

    pub fn shrink_to_fit(&mut self) {
        self.entries.shrink_to_fit();
    }

    /// Adds every entry of `entries`, later ones replacing earlier ones.
    pub fn extend_entries(&mut self, entries: impl IntoIterator<Item = (Key, Value)>) {
        for (key, value) in entries {
            self.insert(key, value);
        }
    }
}

impl<K: Into<Key>> Extend<(K, Value)> for Map {
    fn extend<T: IntoIterator<Item = (K, Value)>>(&mut self, iter: T) {
        for (key, value) in iter {
            self.insert(key.into(), value);
        }
    }
}

impl<K: Into<Key>> FromIterator<(K, Value)> for Map {
    fn from_iter<T: IntoIterator<Item = (K, Value)>>(iter: T) -> Self {
        let mut entries: Vec<(Key, Value)> = iter.into_iter().map(|(key, value)| (key.into(), value)).collect();
        // A stable sort keeps the last of equal keys last, and the dedup below keeps it.
        entries.sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));
        let mut kept: Vec<(Key, Value)> = Vec::with_capacity(entries.len());
        for entry in entries {
            match kept.last_mut() {
                Some(last) if last.0 == entry.0 => *last = entry,
                _ => kept.push(entry),
            }
        }
        kept.shrink_to_fit();
        Map { entries: kept }
    }
}

impl IntoIterator for Map {
    type Item = (Key, Value);
    type IntoIter = std::vec::IntoIter<(Key, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a> IntoIterator for &'a Map {
    type Item = (&'a Key, &'a Value);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (Key, Value)>, fn(&'a (Key, Value)) -> (&'a Key, &'a Value)>;
    fn into_iter(self) -> Self::IntoIter {
        fn pair(entry: &(Key, Value)) -> (&Key, &Value) {
            (&entry.0, &entry.1)
        }
        self.entries.iter().map(pair as fn(&'a (Key, Value)) -> (&'a Key, &'a Value))
    }
}

impl Index<&str> for Map {
    type Output = Value;
    fn index(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
}

impl fmt::Debug for Map {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.entries.iter().map(|(key, value)| (key, value))).finish()
    }
}

impl Serialize for Map {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.entries.len()))?;
        for (key, value) in &self.entries {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

struct MapVisitor;

impl<'de> Visitor<'de> for MapVisitor {
    type Value = Map;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Map, A::Error> {
        let mut entries: Vec<(Key, Value)> = Vec::with_capacity(access.size_hint().unwrap_or(0).min(4096));
        let mut sorted = true;
        while let Some(key) = access.next_key::<std::borrow::Cow<'de, str>>()? {
            let key = Key::from(&*key);
            let value: Value = access.next_value()?;
            if sorted && entries.last().is_some_and(|(last, _)| last.as_str() >= key.as_str()) {
                sorted = false;
            }
            entries.push((key, value));
        }
        if sorted {
            entries.shrink_to_fit();
            return Ok(Map { entries });
        }
        Ok(entries.into_iter().collect())
    }
}

impl<'de> Deserialize<'de> for Map {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Map, D::Error> {
        deserializer.deserialize_map(MapVisitor)
    }
}

// ---------------------------------------------------------------------------------------------
// Value
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map),
}

static NULL: Value = Value::Null;

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(map) => map.get(key),
            _ => None,
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        match self {
            Value::Object(map) => map.get_mut(key),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(text) => Some(text),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Number(number) => number.as_i64(),
            _ => None,
        }
    }

    pub fn is_u64(&self) -> bool {
        matches!(self, Value::Number(number) if number.is_u64())
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(number) => number.as_u64(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(number) => number.as_f64(),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Value>> {
        match self {
            Value::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Map> {
        match self {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Map> {
        match self {
            Value::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    pub fn is_array(&self) -> bool {
        matches!(self, Value::Array(_))
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Value::String(_))
    }

    /// Leaves `Null` in place and returns the old value.
    pub fn take(&mut self) -> Value {
        std::mem::take(self)
    }
}

impl Index<&str> for Value {
    type Output = Value;
    fn index(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
}

impl IndexMut<&str> for Value {
    fn index_mut(&mut self, key: &str) -> &mut Value {
        if self.is_null() {
            *self = Value::Object(Map::new());
        }
        match self {
            Value::Object(map) => {
                if !map.contains_key(key) {
                    map.insert(Key::from(key), Value::Null);
                }
                map.get_mut(key).expect("the key was just inserted")
            }
            _ => panic!("cannot access key {key:?} in a value that is not an object"),
        }
    }
}

impl Index<usize> for Value {
    type Output = Value;
    fn index(&self, index: usize) -> &Value {
        match self {
            Value::Array(items) => items.get(index).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Value::Bool(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Value::String(value.to_string())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Value::String(value)
    }
}

impl From<&String> for Value {
    fn from(value: &String) -> Self {
        Value::String(value.clone())
    }
}

impl From<Map> for Value {
    fn from(value: Map) -> Self {
        Value::Object(value)
    }
}

impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(value: Vec<T>) -> Self {
        Value::Array(value.into_iter().map(Into::into).collect())
    }
}

macro_rules! from_number {
    ($($ty:ty),*) => {
        $(impl From<$ty> for Value {
            fn from(value: $ty) -> Self {
                Value::Number(Number::from(value))
            }
        })*
    };
}

from_number!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl PartialEq<str> for Value {
    fn eq(&self, other: &str) -> bool {
        matches!(self, Value::String(text) if text == other)
    }
}

impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Value::String(text) if text == *other)
    }
}

impl PartialEq<String> for Value {
    fn eq(&self, other: &String) -> bool {
        matches!(self, Value::String(text) if text == other)
    }
}

impl PartialEq<bool> for Value {
    fn eq(&self, other: &bool) -> bool {
        matches!(self, Value::Bool(value) if value == other)
    }
}

macro_rules! eq_number {
    ($($ty:ty => $as:ident => $wide:ty),*) => {
        $(impl PartialEq<$ty> for Value {
            fn eq(&self, other: &$ty) -> bool {
                self.$as().is_some_and(|value| value == <$wide>::from(*other))
            }
        })*
    };
}

eq_number!(i8 => as_i64 => i64, i16 => as_i64 => i64, i32 => as_i64 => i64, i64 => as_i64 => i64, u8 => as_u64 => u64, u16 => as_u64 => u64, u32 => as_u64 => u64, u64 => as_u64 => u64);

impl PartialEq<usize> for Value {
    fn eq(&self, other: &usize) -> bool {
        self.as_u64() == Some(*other as u64)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("Null"),
            Value::Bool(value) => write!(f, "Bool({value})"),
            Value::Number(value) => write!(f, "Number({value})"),
            Value::String(value) => write!(f, "String({value:?})"),
            Value::Array(items) => f.debug_list().entries(items).finish(),
            Value::Object(map) => fmt::Debug::fmt(map, f),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match serde_json::to_string(self) {
            Ok(text) => f.write_str(&text),
            Err(_) => Err(fmt::Error),
        }
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Number(value) => value.serialize(serializer),
            Value::String(value) => serializer.serialize_str(value),
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Value::Object(map) => map.serialize(serializer),
        }
    }
}

struct ValueVisitor;

impl<'de> Visitor<'de> for ValueVisitor {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_string()))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        Deserialize::deserialize(deserializer)
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut access: A) -> Result<Value, A::Error> {
        let mut items = Vec::with_capacity(access.size_hint().unwrap_or(0).min(4096));
        while let Some(item) = access.next_element()? {
            items.push(item);
        }
        items.shrink_to_fit();
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, access: A) -> Result<Value, A::Error> {
        MapVisitor.visit_map(access).map(Value::Object)
    }
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(ValueVisitor)
    }
}

// ---------------------------------------------------------------------------------------------
// Conversion from any `Serialize` value (the leaves of `json!`)
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
pub struct ToValueError(String);

impl fmt::Display for ToValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ToValueError {}

impl ser::Error for ToValueError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        ToValueError(message.to_string())
    }
}

struct ValueSerializer;

struct SeqBuilder(Vec<Value>);
struct MapBuilder {
    map: Map,
    key: Option<Key>,
}
struct VariantSeq {
    name: &'static str,
    items: Vec<Value>,
}
struct VariantMap {
    name: &'static str,
    map: Map,
}

fn wrap(name: &str, value: Value) -> Value {
    let mut map = Map::with_capacity(1);
    map.insert(Key::from(name), value);
    Value::Object(map)
}

impl Serializer for ValueSerializer {
    type Ok = Value;
    type Error = ToValueError;
    type SerializeSeq = SeqBuilder;
    type SerializeTuple = SeqBuilder;
    type SerializeTupleStruct = SeqBuilder;
    type SerializeTupleVariant = VariantSeq;
    type SerializeMap = MapBuilder;
    type SerializeStruct = MapBuilder;
    type SerializeStructVariant = VariantMap;

    fn serialize_bool(self, value: bool) -> Result<Value, ToValueError> {
        Ok(Value::Bool(value))
    }
    fn serialize_i8(self, value: i8) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_i16(self, value: i16) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_i32(self, value: i32) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_i64(self, value: i64) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_u8(self, value: u8) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_u16(self, value: u16) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_u32(self, value: u32) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_u64(self, value: u64) -> Result<Value, ToValueError> {
        Ok(value.into())
    }
    fn serialize_f32(self, value: f32) -> Result<Value, ToValueError> {
        Ok(Value::from(f64::from(value)))
    }
    fn serialize_f64(self, value: f64) -> Result<Value, ToValueError> {
        Ok(Value::from(value))
    }
    fn serialize_char(self, value: char) -> Result<Value, ToValueError> {
        Ok(Value::String(value.to_string()))
    }
    fn serialize_str(self, value: &str) -> Result<Value, ToValueError> {
        Ok(Value::String(value.to_string()))
    }
    fn serialize_bytes(self, value: &[u8]) -> Result<Value, ToValueError> {
        Ok(Value::Array(value.iter().map(|byte| Value::from(*byte)).collect()))
    }
    fn serialize_none(self) -> Result<Value, ToValueError> {
        Ok(Value::Null)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Value, ToValueError> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Value, ToValueError> {
        Ok(Value::Null)
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<Value, ToValueError> {
        Ok(Value::Null)
    }
    fn serialize_unit_variant(self, _name: &'static str, _index: u32, variant: &'static str) -> Result<Value, ToValueError> {
        Ok(Value::String(variant.to_string()))
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _name: &'static str, value: &T) -> Result<Value, ToValueError> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Value, ToValueError> {
        Ok(wrap(variant, value.serialize(ValueSerializer)?))
    }
    fn serialize_seq(self, length: Option<usize>) -> Result<SeqBuilder, ToValueError> {
        Ok(SeqBuilder(Vec::with_capacity(length.unwrap_or(0))))
    }
    fn serialize_tuple(self, length: usize) -> Result<SeqBuilder, ToValueError> {
        self.serialize_seq(Some(length))
    }
    fn serialize_tuple_struct(self, _name: &'static str, length: usize) -> Result<SeqBuilder, ToValueError> {
        self.serialize_seq(Some(length))
    }
    fn serialize_tuple_variant(self, _name: &'static str, _index: u32, variant: &'static str, length: usize) -> Result<VariantSeq, ToValueError> {
        Ok(VariantSeq { name: variant, items: Vec::with_capacity(length) })
    }
    fn serialize_map(self, length: Option<usize>) -> Result<MapBuilder, ToValueError> {
        Ok(MapBuilder { map: Map::with_capacity(length.unwrap_or(0)), key: None })
    }
    fn serialize_struct(self, _name: &'static str, length: usize) -> Result<MapBuilder, ToValueError> {
        self.serialize_map(Some(length))
    }
    fn serialize_struct_variant(self, _name: &'static str, _index: u32, variant: &'static str, length: usize) -> Result<VariantMap, ToValueError> {
        Ok(VariantMap { name: variant, map: Map::with_capacity(length) })
    }
}

impl ser::SerializeSeq for SeqBuilder {
    type Ok = Value;
    type Error = ToValueError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ToValueError> {
        self.0.push(value.serialize(ValueSerializer)?);
        Ok(())
    }
    fn end(mut self) -> Result<Value, ToValueError> {
        self.0.shrink_to_fit();
        Ok(Value::Array(self.0))
    }
}

impl ser::SerializeTuple for SeqBuilder {
    type Ok = Value;
    type Error = ToValueError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ToValueError> {
        ser::SerializeSeq::serialize_element(self, value)
    }
    fn end(self) -> Result<Value, ToValueError> {
        ser::SerializeSeq::end(self)
    }
}

impl ser::SerializeTupleStruct for SeqBuilder {
    type Ok = Value;
    type Error = ToValueError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ToValueError> {
        ser::SerializeSeq::serialize_element(self, value)
    }
    fn end(self) -> Result<Value, ToValueError> {
        ser::SerializeSeq::end(self)
    }
}

impl ser::SerializeTupleVariant for VariantSeq {
    type Ok = Value;
    type Error = ToValueError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ToValueError> {
        self.items.push(value.serialize(ValueSerializer)?);
        Ok(())
    }
    fn end(self) -> Result<Value, ToValueError> {
        Ok(wrap(self.name, Value::Array(self.items)))
    }
}

struct KeySerializer;

impl Serializer for KeySerializer {
    type Ok = Key;
    type Error = ToValueError;
    type SerializeSeq = ser::Impossible<Key, ToValueError>;
    type SerializeTuple = ser::Impossible<Key, ToValueError>;
    type SerializeTupleStruct = ser::Impossible<Key, ToValueError>;
    type SerializeTupleVariant = ser::Impossible<Key, ToValueError>;
    type SerializeMap = ser::Impossible<Key, ToValueError>;
    type SerializeStruct = ser::Impossible<Key, ToValueError>;
    type SerializeStructVariant = ser::Impossible<Key, ToValueError>;

    fn serialize_str(self, value: &str) -> Result<Key, ToValueError> {
        Ok(Key::from(value))
    }
    fn serialize_char(self, value: char) -> Result<Key, ToValueError> {
        Ok(Key::from(value.to_string()))
    }
    fn serialize_bool(self, value: bool) -> Result<Key, ToValueError> {
        Ok(Key::from(value.to_string()))
    }
    fn serialize_i64(self, value: i64) -> Result<Key, ToValueError> {
        Ok(Key::from(value.to_string()))
    }
    fn serialize_u64(self, value: u64) -> Result<Key, ToValueError> {
        Ok(Key::from(value.to_string()))
    }
    fn serialize_i8(self, value: i8) -> Result<Key, ToValueError> {
        self.serialize_i64(value.into())
    }
    fn serialize_i16(self, value: i16) -> Result<Key, ToValueError> {
        self.serialize_i64(value.into())
    }
    fn serialize_i32(self, value: i32) -> Result<Key, ToValueError> {
        self.serialize_i64(value.into())
    }
    fn serialize_u8(self, value: u8) -> Result<Key, ToValueError> {
        self.serialize_u64(value.into())
    }
    fn serialize_u16(self, value: u16) -> Result<Key, ToValueError> {
        self.serialize_u64(value.into())
    }
    fn serialize_u32(self, value: u32) -> Result<Key, ToValueError> {
        self.serialize_u64(value.into())
    }
    fn serialize_unit_variant(self, _name: &'static str, _index: u32, variant: &'static str) -> Result<Key, ToValueError> {
        Ok(Key::from(variant))
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _name: &'static str, value: &T) -> Result<Key, ToValueError> {
        value.serialize(self)
    }
    fn serialize_f32(self, _value: f32) -> Result<Key, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_f64(self, _value: f64) -> Result<Key, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_bytes(self, _value: &[u8]) -> Result<Key, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_none(self) -> Result<Key, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<Key, ToValueError> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Key, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<Key, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        _value: &T,
    ) -> Result<Key, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_seq(self, _length: Option<usize>) -> Result<Self::SerializeSeq, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_tuple(self, _length: usize) -> Result<Self::SerializeTuple, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_tuple_struct(self, _name: &'static str, _length: usize) -> Result<Self::SerializeTupleStruct, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        _length: usize,
    ) -> Result<Self::SerializeTupleVariant, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_map(self, _length: Option<usize>) -> Result<Self::SerializeMap, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_struct(self, _name: &'static str, _length: usize) -> Result<Self::SerializeStruct, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        _length: usize,
    ) -> Result<Self::SerializeStructVariant, ToValueError> {
        Err(ser::Error::custom("a JSON object key must be a string"))
    }
}

impl ser::SerializeMap for MapBuilder {
    type Ok = Value;
    type Error = ToValueError;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), ToValueError> {
        self.key = Some(key.serialize(KeySerializer)?);
        Ok(())
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), ToValueError> {
        let key = self.key.take().ok_or_else(|| ser::Error::custom("a map value came before its key"))?;
        self.map.insert(key, value.serialize(ValueSerializer)?);
        Ok(())
    }
    fn end(mut self) -> Result<Value, ToValueError> {
        self.map.shrink_to_fit();
        Ok(Value::Object(self.map))
    }
}

impl ser::SerializeStruct for MapBuilder {
    type Ok = Value;
    type Error = ToValueError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> Result<(), ToValueError> {
        self.map.insert(Key::from(key), value.serialize(ValueSerializer)?);
        Ok(())
    }
    fn end(self) -> Result<Value, ToValueError> {
        ser::SerializeMap::end(self)
    }
}

impl ser::SerializeStructVariant for VariantMap {
    type Ok = Value;
    type Error = ToValueError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> Result<(), ToValueError> {
        self.map.insert(Key::from(key), value.serialize(ValueSerializer)?);
        Ok(())
    }
    fn end(self) -> Result<Value, ToValueError> {
        Ok(wrap(self.name, Value::Object(self.map)))
    }
}

/// Converts any serializable value; a value that cannot be a JSON value becomes `Null`, as a
/// `json!` leaf of the `serde_json` macro would panic on. Fails only for non-string map keys.
pub fn try_to_value<T: ?Sized + Serialize>(value: &T) -> Result<Value, ToValueError> {
    value.serialize(ValueSerializer)
}

/// The leaf conversion of [`json!`].
pub fn to_value<T: ?Sized + Serialize>(value: &T) -> Value {
    try_to_value(value).unwrap_or(Value::Null)
}

/// Reads a typed value from a compact value, through its JSON text. For small values.
pub fn from_value<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, serde_json::Error> {
    let bytes = serde_json::to_vec(value)?;
    serde_json::from_slice(&bytes)
}

/// Reads each element of an array as `T`, one at a time, so no copy of the whole array exists.
pub fn from_array<T: serde::de::DeserializeOwned>(value: &Value) -> Result<Vec<T>, serde_json::Error> {
    let Some(items) = value.as_array() else {
        return Err(<serde_json::Error as de::Error>::custom("expected an array"));
    };
    let mut buffer = Vec::new();
    let mut parsed = Vec::with_capacity(items.len());
    for item in items {
        buffer.clear();
        serde_json::to_writer(&mut buffer, item)?;
        parsed.push(serde_json::from_slice(&buffer)?);
    }
    Ok(parsed)
}

// ---------------------------------------------------------------------------------------------
// Edges to `serde_json::Value` (headers, canonical hashes)
// ---------------------------------------------------------------------------------------------

pub fn to_json(value: &Value) -> serde_json::Value {
    match value {
        Value::Null => serde_json::Value::Null,
        Value::Bool(value) => serde_json::Value::Bool(*value),
        Value::Number(number) => serde_json::Value::Number(number.clone()),
        Value::String(text) => serde_json::Value::String(text.clone()),
        Value::Array(items) => serde_json::Value::Array(items.iter().map(to_json).collect()),
        Value::Object(map) => serde_json::Value::Object(map.iter().map(|(key, value)| (key.as_str().to_string(), to_json(value))).collect()),
    }
}

pub fn from_json(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(value) => Value::Bool(*value),
        serde_json::Value::Number(number) => Value::Number(number.clone()),
        serde_json::Value::String(text) => Value::String(text.clone()),
        serde_json::Value::Array(items) => Value::Array(items.iter().map(from_json).collect()),
        serde_json::Value::Object(map) => Value::Object(map.iter().map(|(key, value)| (Key::from(key.as_str()), from_json(value))).collect()),
    }
}

/// The value of a JavaScript array-index key, if `key` is one (`hoi4_core::canonical`).
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    if !key.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: u64 = key.parse().ok()?;
    (value < u64::from(u32::MAX)).then_some(value as u32)
}

fn compare_keys(left: &str, right: &str) -> std::cmp::Ordering {
    match (array_index(left), array_index(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => hoi4_core::canonical::compare_code_units(left, right),
    }
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&hoi4_core::canonical::canonical_json(&serde_json::Value::Number(number.clone()))),
        Value::String(text) => out.push_str(&serde_json::to_string(text).unwrap_or_default()),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut members: Vec<(&Key, &Value)> = map.iter().collect();
            members.sort_by(|left, right| compare_keys(left.0, right.0));
            out.push('{');
            for (index, (key, member)) in members.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(key.as_str()).unwrap_or_default());
                out.push(':');
                write_canonical(member, out);
            }
            out.push('}');
        }
    }
}

/// The canonical JSON text of a value (`hoi4_core::canonical::canonical_json`).
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

/// The SHA-256 of the canonical JSON of a value (`hoi4_core::canonical::hash_canonical`).
pub fn hash_canonical(value: &Value) -> String {
    hoi4_core::canonical::sha256_hex(canonical_json(value).as_bytes())
}

// ---------------------------------------------------------------------------------------------
// json!
// ---------------------------------------------------------------------------------------------

/// Builds a [`Value`], with the syntax of `serde_json::json!`.
macro_rules! json {
    ($($json:tt)+) => {
        $crate::val::json_internal!($($json)+)
    };
}

macro_rules! json_internal {
    (@array [$($elems:expr,)*]) => {
        ::std::vec![$($elems,)*]
    };
    (@array [$($elems:expr),*]) => {
        ::std::vec![$($elems),*]
    };
    (@array [$($elems:expr,)*] null $($rest:tt)*) => {
        $crate::val::json_internal!(@array [$($elems,)* $crate::val::json_internal!(null)] $($rest)*)
    };
    (@array [$($elems:expr,)*] true $($rest:tt)*) => {
        $crate::val::json_internal!(@array [$($elems,)* $crate::val::json_internal!(true)] $($rest)*)
    };
    (@array [$($elems:expr,)*] false $($rest:tt)*) => {
        $crate::val::json_internal!(@array [$($elems,)* $crate::val::json_internal!(false)] $($rest)*)
    };
    (@array [$($elems:expr,)*] [$($array:tt)*] $($rest:tt)*) => {
        $crate::val::json_internal!(@array [$($elems,)* $crate::val::json_internal!([$($array)*])] $($rest)*)
    };
    (@array [$($elems:expr,)*] {$($map:tt)*} $($rest:tt)*) => {
        $crate::val::json_internal!(@array [$($elems,)* $crate::val::json_internal!({$($map)*})] $($rest)*)
    };
    (@array [$($elems:expr,)*] $next:expr, $($rest:tt)*) => {
        $crate::val::json_internal!(@array [$($elems,)* $crate::val::json_internal!($next),] $($rest)*)
    };
    (@array [$($elems:expr,)*] $last:expr) => {
        $crate::val::json_internal!(@array [$($elems,)* $crate::val::json_internal!($last)])
    };
    (@array [$($elems:expr),*] , $($rest:tt)*) => {
        $crate::val::json_internal!(@array [$($elems,)*] $($rest)*)
    };

    (@object $object:ident () () ()) => {};
    (@object $object:ident [$($key:tt)+] ($value:expr) , $($rest:tt)*) => {
        let _ = $object.insert($crate::val::json_key!($($key)+), $value);
        $crate::val::json_internal!(@object $object () ($($rest)*) ($($rest)*));
    };
    (@object $object:ident [$($key:tt)+] ($value:expr)) => {
        let _ = $object.insert($crate::val::json_key!($($key)+), $value);
    };
    (@object $object:ident ($($key:tt)+) (: null $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object [$($key)+] ($crate::val::json_internal!(null)) $($rest)*);
    };
    (@object $object:ident ($($key:tt)+) (: true $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object [$($key)+] ($crate::val::json_internal!(true)) $($rest)*);
    };
    (@object $object:ident ($($key:tt)+) (: false $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object [$($key)+] ($crate::val::json_internal!(false)) $($rest)*);
    };
    (@object $object:ident ($($key:tt)+) (: [$($array:tt)*] $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object [$($key)+] ($crate::val::json_internal!([$($array)*])) $($rest)*);
    };
    (@object $object:ident ($($key:tt)+) (: {$($map:tt)*} $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object [$($key)+] ($crate::val::json_internal!({$($map)*})) $($rest)*);
    };
    (@object $object:ident ($($key:tt)+) (: $value:expr , $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object [$($key)+] ($crate::val::json_internal!($value)) , $($rest)*);
    };
    (@object $object:ident ($($key:tt)+) (: $value:expr) $copy:tt) => {
        $crate::val::json_internal!(@object $object [$($key)+] ($crate::val::json_internal!($value)));
    };
    (@object $object:ident () (($key:expr) : $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object ($key) (: $($rest)*) (: $($rest)*));
    };
    (@object $object:ident ($($key:tt)*) ($tt:tt $($rest:tt)*) $copy:tt) => {
        $crate::val::json_internal!(@object $object ($($key)* $tt) ($($rest)*) ($($rest)*));
    };

    (null) => {
        $crate::val::Value::Null
    };
    (true) => {
        $crate::val::Value::Bool(true)
    };
    (false) => {
        $crate::val::Value::Bool(false)
    };
    ([]) => {
        $crate::val::Value::Array(::std::vec![])
    };
    ([ $($tt:tt)+ ]) => {
        $crate::val::Value::Array($crate::val::json_internal!(@array [] $($tt)+))
    };
    ({}) => {
        $crate::val::Value::Object($crate::val::Map::new())
    };
    ({ $($tt:tt)+ }) => {
        $crate::val::Value::Object({
            let mut object = $crate::val::Map::new();
            $crate::val::json_internal!(@object object () ($($tt)+) ($($tt)+));
            object
        })
    };
    ($other:expr) => {
        $crate::val::to_value(&$other)
    };
}

/// The key of a `json!` entry. A literal key is interned once per call site, so building a record
/// costs an atomic increment per key instead of a hash lookup.
macro_rules! json_key {
    ($key:literal) => {{
        static KEY: ::std::sync::OnceLock<$crate::val::Key> = ::std::sync::OnceLock::new();
        KEY.get_or_init(|| $crate::val::Key::from($key)).clone()
    }};
    ($($key:tt)+) => {
        $crate::val::Key::from($($key)+)
    };
}

pub(crate) use json;
pub(crate) use json_internal;
pub(crate) use json_key;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_thirty_two_bytes() {
        assert_eq!(std::mem::size_of::<Value>(), 32);
    }

    #[test]
    fn an_object_iterates_in_key_byte_order_like_a_btree_map() {
        let mut map = Map::new();
        for key in ["b", "a", "C", "ab", "_x", "10", "2"] {
            map.insert(key.into(), Value::from(1));
        }
        let keys: Vec<&str> = map.keys().map(Key::as_str).collect();
        let mut expected = keys.clone();
        expected.sort_unstable();
        assert_eq!(keys, expected);
        assert_eq!(map.len(), 7);
        assert_eq!(map.insert("a".into(), Value::from(2)), Some(Value::from(1)));
        assert_eq!(map.get("a"), Some(&Value::from(2)));
        assert_eq!(map.remove("a"), Some(Value::from(2)));
        assert!(!map.contains_key("a"));
    }

    #[test]
    fn json_builds_the_same_text_as_serde_json() {
        let name = "x".to_string();
        let list = vec!["p".to_string(), "q".to_string()];
        let built = json!({ "name": name, "n": 3, "f": 1.5, "ok": true, "none": null, "list": list, "nested": { "a": [1, 2, { "b": false }] }, "o": Some(4), "z": None::<u8> });
        let reference = serde_json::json!({ "name": "x", "n": 3, "f": 1.5, "ok": true, "none": null, "list": ["p", "q"], "nested": { "a": [1, 2, { "b": false }] }, "o": 4, "z": null });
        assert_eq!(to_json(&built), reference);
        assert_eq!(serde_json::to_string(&built).unwrap(), serde_json::to_string(&reference).unwrap());
    }

    #[test]
    fn json_keys_may_be_expressions() {
        let key = "dyn".to_string();
        let value = json!({ (key.clone()): 1, "static": 2 });
        assert_eq!(value["dyn"], Value::from(1));
        assert_eq!(value["static"], Value::from(2));
    }

    #[test]
    fn round_trips_through_text_and_json_values() {
        let text = r#"{"z":[1,-2,3.5,"s",null,true],"a":{"k":"v"},"m":18446744073709551615}"#;
        let parsed: Value = serde_json::from_str(text).unwrap();
        let reference: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(to_json(&parsed), reference);
        assert_eq!(from_json(&reference), parsed);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), serde_json::to_string(&reference).unwrap());
        assert_eq!(parsed["a"]["k"].as_str(), Some("v"));
        assert_eq!(parsed["missing"], Value::Null);
        assert_eq!(parsed["z"][1].as_i64(), Some(-2));
    }

    #[test]
    fn the_canonical_hash_equals_the_core_hash() {
        let text = r#"{"b":1,"10":2,"a":{"y":[1,2.5],"x":null},"2":4}"#;
        let compact: Value = serde_json::from_str(text).unwrap();
        let reference: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(hash_canonical(&compact), hoi4_core::canonical::hash_canonical(&reference));
        assert_eq!(canonical_json(&compact), hoi4_core::canonical::canonical_json(&reference));
    }

    #[test]
    fn index_mut_creates_keys_and_take_leaves_null() {
        let mut value = Value::Null;
        value["a"] = Value::from("x");
        value["b"] = json!([1]);
        assert_eq!(value["a"].as_str(), Some("x"));
        let taken = value["b"].take();
        assert_eq!(taken, json!([1]));
        assert!(value["b"].is_null());
    }

    #[test]
    fn typed_reads_go_through_json_text() {
        #[derive(serde::Deserialize, Debug, PartialEq)]
        struct Item {
            id: String,
        }
        let array = json!([{ "id": "a" }, { "id": "b" }]);
        assert_eq!(from_array::<Item>(&array).unwrap(), vec![Item { id: "a".into() }, Item { id: "b".into() }]);
        assert_eq!(from_value::<Item>(&json!({ "id": "c" })).unwrap(), Item { id: "c".into() });
    }

    #[test]
    fn shared_keys_are_one_allocation() {
        let first = Key::from("offset");
        let second = Key::from(String::from("offset"));
        assert!(Arc::ptr_eq(&first.0, &second.0));
    }
}
