//! A structural comparison. Keep original scalar spellings (including big
//! integers) and object order. Only visible rows need text layout.
use crate::pages::FileType;
use anyhow::{Result, ensure};
use indexmap::IndexMap;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::{ops::Range, sync::Arc};

type Pair<'a> = [Option<&'a RawValue>; 2];

struct Object<'a>(IndexMap<String, &'a RawValue>);

impl<'de> Deserialize<'de> for Object<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = Object<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut entries = IndexMap::new();
                while let Some((key, value)) = map.next_entry()? {
                    if entries.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom(
                            "Duplicate key. Switch to JSON source to inspect it.",
                        ));
                    }
                }
                Ok(Object(entries))
            }
        }
        d.deserialize_map(Keys)
    }
}

// Direct children are contiguous, so painting row N of a million-item array
// needs no walk over its predecessors. Keys of arrays cost no allocation.
#[derive(Default)]
pub(super) struct Node {
    pub parent: usize,
    key: Option<Box<str>>,
    pub span: [Range<usize>; 2],
    pub children: Range<usize>,
    pub changed: bool,
}

pub(super) struct Index {
    pub source: [Arc<String>; 2],
    pub nodes: Vec<Node>,
    pub compare: bool,
    pub file_type: FileType,
    pub encoding: &'static str,
}

impl Index {
    pub fn parse(
        data: [Option<String>; 2],
        file_type: FileType,
        encoding: &'static str,
        cancel: &impl Fn() -> bool,
    ) -> Result<Self> {
        let compare = data.iter().all(Option::is_some);
        let source = data.map(|s| Arc::new(s.unwrap_or_default()));
        let mut index = Self {
            source: source.clone(),
            nodes: vec![Node::default()],
            compare,
            file_type,
            encoding,
        };
        let [a, b] = source.each_ref().map(|s| {
            if s.is_empty() {
                Ok(None)
            } else {
                serde_json::from_str::<&RawValue>(s).map(Some)
            }
        });
        let pair = [a?, b?];
        ensure!(pair.iter().any(Option::is_some), "Empty JSON document");
        index.build(0, pair, 0, cancel)?;
        Ok(index)
    }

    fn build(
        &mut self,
        id: usize,
        pair: Pair<'_>,
        depth: usize,
        cancel: &impl Fn() -> bool,
    ) -> Result<bool> {
        ensure!(depth <= 128, "Deep JSON. Switch to JSON source to read it.");
        ensure!(!cancel(), "Cancelled");
        let mut objects = IndexMap::<String, Pair<'_>>::new();
        let mut arrays = [Vec::new(), Vec::new()];
        let mut changed = false;
        for (i, v) in pair.into_iter().enumerate() {
            let Some(v) = v else { continue };
            let raw = v.get();
            // RawValue borrows from the input. Store offsets so the index can
            // travel to the UI without self-references or a copy per scalar.
            let start = raw.as_ptr() as usize - self.source[i].as_ptr() as usize;
            self.nodes[id].span[i] = start..start + raw.len();
            match raw.as_bytes()[0] {
                b'{' => {
                    let Object(entries) = serde_json::from_str(raw)?;
                    for (k, v) in entries {
                        objects.entry(k).or_default()[i] = Some(v);
                    }
                }
                b'[' => arrays[i] = serde_json::from_str(raw)?,
                _ => {}
            }
        }
        if self.compare {
            changed = match pair {
                [Some(l), Some(r)] => match (l.get().as_bytes()[0], r.get().as_bytes()[0]) {
                    (b'{', b'{') | (b'[', b'[') => false,
                    _ => l.get() != r.get(),
                },
                _ => true,
            };
        }
        let start = self.nodes.len();
        let count = objects.len() + arrays[0].len().max(arrays[1].len());
        self.nodes[id].children = start..start + count;
        self.nodes.resize_with(start + count, Node::default);
        let entries = objects
            .into_iter()
            .map(|(k, v)| (Some(k.into_boxed_str()), v));
        let items = (0..arrays[0].len().max(arrays[1].len()))
            .map(|i| (None, arrays.each_ref().map(|s| s.get(i).copied())));
        for (i, (key, child)) in entries.chain(items).enumerate() {
            self.nodes[start + i].parent = id;
            self.nodes[start + i].key = key;
            changed |= self.build(start + i, child, depth + 1, cancel)?;
        }
        self.nodes[id].changed = changed;
        Ok(changed)
    }

    pub fn key(&self, id: usize) -> std::borrow::Cow<'_, str> {
        if id == 0 {
            return "$".into();
        }
        let n = &self.nodes[id];
        match &n.key {
            Some(s) => s.as_ref().into(),
            None => {
                let siblings = self.nodes[n.parent].children.clone();
                // When an object becomes an array the old keys precede indices.
                let offset = self.nodes[siblings.clone()].partition_point(|n| n.key.is_some());
                (id - siblings.start - offset).to_string().into()
            }
        }
    }

    pub fn raw(&self, id: usize, side: usize) -> &str {
        &self.source[side][self.nodes[id].span[side].clone()]
    }

    pub fn value(&self, id: usize) -> &str {
        self.raw(id, usize::from(!self.nodes[id].span[1].is_empty()))
    }

    pub fn path(&self, mut id: usize) -> Vec<usize> {
        let mut ids = vec![id];
        while id != 0 {
            id = self.nodes[id].parent;
            ids.push(id);
        }
        ids.reverse();
        ids
    }

    pub fn pointer(&self, id: usize) -> String {
        let mut path = String::new();
        for n in self.path(id).into_iter().skip(1) {
            path.push('/');
            path.push_str(&self.key(n).replace('~', "~0").replace('/', "~1"));
        }
        path
    }

    // Follow the same field path in a sibling record. A missing field is
    // distinct from a field whose JSON value is null.
    pub fn related(&self, mut item: usize, tail: &[usize]) -> Option<usize> {
        for &field in tail {
            let children = self.nodes[item].children.clone();
            let expected = &self.nodes[field];
            item = if expected.key.is_some() {
                children
                    .into_iter()
                    .find(|&n| self.nodes[n].key == expected.key)?
            } else {
                let offset = field - self.nodes[expected.parent].children.start;
                children.into_iter().nth(offset)?
            };
        }
        Some(item)
    }

    pub fn identity(&self, id: usize) -> Option<&str> {
        let mut best = None;
        for child in self.nodes[id].children.clone().take(32) {
            let priority = match self.nodes[child].key.as_deref() {
                Some("name" | "title" | "label") => 0,
                Some("id" | "key" | "slug") => 1,
                _ => continue,
            };
            let val = self.value(child);
            if !val.starts_with(['{', '[']) && best.is_none_or(|(rank, _)| priority < rank) {
                best = Some((priority, val));
            }
        }
        best.map(|(_, v)| v)
    }

    pub fn summary(&self, id: usize) -> String {
        let raw = self.value(id);
        if raw.starts_with(['[', '{']) {
            let range = self.nodes[id].children.clone();
            if raw.starts_with('{')
                && self.nodes[id].key.is_none()
                && let Some(v) = self.identity(id)
            {
                return snippet(v);
            }
            let unit = if raw.starts_with('{') { "key" } else { "item" };
            return format!(
                "{} {unit}{}",
                range.len(),
                if range.len() == 1 { "" } else { "s" }
            );
        }
        snippet(raw)
    }
}

pub(super) fn snippet(value: &str) -> String {
    let s = &value[..value.floor_char_boundary(value.len().min(512))];
    if s.len() != value.len() {
        format!("{s}…")
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(a: &str, b: &str) -> Result<Index> {
        Index::parse(
            [Some(a.into()), Some(b.into())],
            Default::default(),
            "UTF-8",
            &|| false,
        )
    }
    #[test]
    fn compares_keys_in_source_order_and_arrays_by_index() -> Result<()> {
        let t = parse(
            r#"{"z":true,"x/y":[{"~":1234567890123456789012345}],"gone":0}"#,
            r#"{"x/y":[{"~":1234567890123456789012346}],"z":true,"added":0}"#,
        )?;
        assert_eq!(t.pointer(6), "/x~1y/0/~0");
        assert!(t.nodes[6].changed);
        assert!(t.raw(3, 1).is_empty());
        assert!(t.raw(4, 0).is_empty());
        assert_eq!(t.raw(6, 0), "1234567890123456789012345");
        assert!(!parse(r#"{"a":1,"b":2}"#, r#"{ "b":2, "a":1 }"#)?.nodes[0].changed);
        assert!(parse("null", r#"{"a":1,"a":2}"#).is_err());
        Ok(())
    }
    #[test]
    fn related_fields_distinguish_missing_and_null() -> Result<()> {
        let t = Index::parse(
            [
                None,
                Some(r#"[{"a":{"b":1}},{"name":"Sky","a":{"b":null}},{}]"#.into()),
            ],
            Default::default(),
            "UTF-8",
            &|| false,
        )?;
        assert_eq!(t.pointer(5), "/0/a/b");
        assert_eq!(t.value(t.related(2, &[4, 5]).unwrap()), "null");
        assert_eq!(t.related(3, &[4, 5]), None);
        assert_eq!(t.summary(2), r#""Sky""#);
        assert!(!t.nodes.iter().any(|n| n.changed));
        Ok(())
    }
}
