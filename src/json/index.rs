//! A structural comparison. Keep original scalar spellings (including big
//! integers) and object order. Only visible rows need text layout.
use super::{
    array,
    input::{self, Side},
};
use crate::pages::FileInfo;
use anyhow::{Context as _, Result, ensure};
use indexmap::IndexMap;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::{ops::Range, sync::Arc};

pub(super) type Pair<'a> = [Option<&'a RawValue>; 2];

struct Object<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Object<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Keys;
        impl<'de> Visitor<'de> for Keys {
            type Value = Object<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Object(entries))
            }
        }
        d.deserialize_map(Keys)
    }
}

// A pair of source indices fits in the same space as a boxed field name.
// An absent member carries the insertion point in that version.
#[derive(Clone, PartialEq)]
pub(super) enum Part {
    Field(Box<str>),
    Item([u32; 2]),
}

impl Default for Part {
    fn default() -> Self {
        Self::Item([0; 2])
    }
}

// Direct children are contiguous, so painting row N of a million-item array
// needs no walk over its predecessors. Keys of arrays cost no allocation.
#[derive(Default)]
pub(super) struct Node {
    pub parent: usize,
    pub key: Part,
    pub span: [Range<usize>; 2],
    pub children: Range<usize>,
    // Depth-first change ordinals. Two u32s replace the old padded bool.
    // The range is empty for unchanged nodes. A wholly added, removed or
    // replaced subtree shares a single stop with all its descendants.
    pub changes: Range<u32>,
}

impl Node {
    pub fn side(&self) -> usize {
        usize::from(!self.span[1].is_empty())
    }

    pub fn field(&self) -> Option<&str> {
        match &self.key {
            Part::Field(name) => Some(name),
            Part::Item(_) => None,
        }
    }

    pub fn changed(&self) -> bool {
        !self.changes.is_empty()
    }
}

pub(super) struct Index {
    pub source: [Arc<String>; 2],
    pub nodes: Vec<Node>,
    pub compare: bool,
    pub source_changed: bool,
    records: bool,
    pub file_info: FileInfo,
    pub encoding: &'static str,
}

impl Index {
    pub fn parse(
        data: [Option<String>; 2],
        file_info: FileInfo,
        encoding: &'static str,
        lines: bool,
        cancel: &impl Fn() -> bool,
    ) -> Result<Self> {
        let compare = data.iter().all(Option::is_some);
        let source = data.map(|s| Arc::new(s.unwrap_or_default()));
        let [a, b] = source.each_ref().map(|s| input::clean(s));
        let clean = [a.context(Side(0))?, b.context(Side(1))?];
        let clean = clean.each_ref().map(|s| s.as_ref());
        let records = lines || clean.into_iter().any(input::looks_like_lines);
        let mut index = Self {
            source: source.clone(),
            nodes: vec![Node::default()],
            compare,
            source_changed: compare && source[0] != source[1],
            records,
            file_info,
            encoding,
        };
        let [a, b] = clean.map(|s| {
            if records || s.trim().is_empty() {
                Ok(None)
            } else {
                serde_json::from_str::<&RawValue>(s).map(Some)
            }
        });
        let pair = [a.context(Side(0))?, b.context(Side(1))?];
        ensure!(
            records || pair.iter().any(Option::is_some),
            "Empty JSON document"
        );
        index.build(0, pair, clean, 0, 0, cancel)?;
        Ok(index)
    }

    fn build(
        &mut self,
        id: usize,
        pair: Pair<'_>,
        clean: [&str; 2],
        depth: usize,
        first: u32,
        cancel: &impl Fn() -> bool,
    ) -> Result<u32> {
        ensure!(depth <= 128, "Deep JSON. Switch to JSON source to read it.");
        ensure!(!cancel(), "Cancelled");
        let mut objects = IndexMap::<String, Pair<'_>>::new();
        let mut arrays = [Vec::new(), Vec::new()];
        for (i, v) in pair.into_iter().enumerate() {
            if self.records && id == 0 {
                // A virtual array preserves the original record offsets.
                self.nodes[0].span[i] = 0..self.source[i].len();
                for record in input::records(clean[i]) {
                    ensure!(!cancel(), "Cancelled");
                    arrays[i].push(record.context(Side(i))?);
                }
                continue;
            }
            let Some(v) = v else { continue };
            let raw = v.get();
            self.nodes[id].span[i] = input::range(clean[i], raw);
            match raw.as_bytes()[0] {
                b'{' => {
                    let Object(entries) = serde_json::from_str(raw).context(Side(i))?;
                    for (k, v) in entries {
                        // This map is also the duplicate-key check. Locate the
                        // key in the document, not relative to a nested object.
                        let field = objects.entry(k);
                        if let indexmap::map::Entry::Occupied(entry) = &field
                            && entry.get()[i].is_some()
                        {
                            let before = &clean[i][..input::range(clean[i], v.get()).start];
                            let key = before.trim_end_matches([' ', '\n', '\r', '\t', ':']);
                            let message = format!("Duplicate key {:?}", snippet(entry.key()));
                            return Err(input::Problem::after(key, message)).context(Side(i));
                        }
                        field.or_default()[i] = Some(v);
                    }
                }
                b'[' => arrays[i] = serde_json::from_str(raw).context(Side(i))?,
                _ => {}
            }
        }
        let direct =
            self.compare && !self.shared_container(id) && self.raw(id, 0) != self.raw(id, 1);
        let mut next = first;
        if !objects.is_empty() || arrays.iter().any(|items| !items.is_empty()) {
            let start = self.nodes.len();
            let items = array::align(arrays)?;
            let count = objects.len() + items.len();
            self.nodes[id].children = start..start + count;
            self.nodes.resize_with(start + count, Node::default);
            let entries = objects
                .into_iter()
                .map(|(k, v)| (Part::Field(k.into_boxed_str()), v));
            let child_depth = if self.is_records(id) { 0 } else { depth + 1 };
            for (i, (key, child)) in entries.chain(items).enumerate() {
                self.nodes[start + i].parent = id;
                self.nodes[start + i].key = key;
                let end = self.build(start + i, child, clean, child_depth, next, cancel)?;
                if !direct {
                    next = end;
                }
            }
        }
        if direct {
            next = first
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("Too many JSON changes"))?;
        }
        self.nodes[id].changes = first..next;
        Ok(next)
    }

    pub fn shared_container(&self, id: usize) -> bool {
        self.is_records(id)
            || matches!(
                (
                    self.raw(id, 0).as_bytes().first(),
                    self.raw(id, 1).as_bytes().first()
                ),
                (Some(b'{'), Some(b'{')) | (Some(b'['), Some(b'['))
            )
    }

    // Children are contiguous and their change ranges are ordered. Jump
    // directly to a stop even in large arrays without a second node list.
    pub fn change_at(&self, n: u32) -> usize {
        let mut id = 0;
        while self.shared_container(id) {
            let children = self.nodes[id].children.clone();
            let offset = self.nodes[children.clone()].partition_point(|node| node.changes.end <= n);
            id = children.start + offset;
        }
        id
    }

    pub fn key(&self, id: usize) -> std::borrow::Cow<'_, str> {
        if id == 0 {
            return "$".into();
        }
        let n = &self.nodes[id];
        match &n.key {
            Part::Field(s) => s.as_ref().into(),
            Part::Item(at) => at[n.side()].to_string().into(),
        }
    }

    // When the two sides have different container types, the object
    // fields precede array items. A key named "0" remains a separate field.
    pub fn items(&self, parent: usize) -> Range<usize> {
        let mut range = self.nodes[parent].children.clone();
        let fields = &self.nodes[range.clone()];
        if fields.first().is_some_and(|n| n.field().is_some()) {
            range.start += fields.partition_point(|n| n.field().is_some());
        }
        range
    }

    pub fn child(&self, parent: usize, key: &Part, side: usize) -> Option<usize> {
        match key {
            Part::Field(_) => self.nodes[parent]
                .children
                .clone()
                .find(|&n| self.nodes[n].key == *key),
            Part::Item(at) => {
                let items = self.items(parent);
                // Absent entries precede the real member at the same offset.
                let end = self.nodes[items.clone()]
                    .partition_point(|n| matches!(n.key, Part::Item(p) if p[side] <= at[side]));
                let id = items.start + end.checked_sub(1)?;
                let n = &self.nodes[id];
                (matches!(n.key, Part::Item(p) if p[side] == at[side]) && !n.span[side].is_empty())
                    .then_some(id)
            }
        }
    }

    pub fn is_records(&self, id: usize) -> bool {
        id == 0 && self.records
    }

    // Include comments before and after the root when previewing or copying
    // the whole document. Child spans cover only the requested value.
    pub fn fragment(&self, id: usize, side: usize) -> Range<usize> {
        if id == 0 {
            0..self.source[side].len()
        } else {
            self.nodes[id].span[side].clone()
        }
    }

    pub fn raw(&self, id: usize, side: usize) -> &str {
        &self.source[side][self.nodes[id].span[side].clone()]
    }

    pub fn value(&self, id: usize) -> &str {
        self.raw(id, self.nodes[id].side())
    }

    // Child ranges contain only the values. A key (including an escaped
    // spelling) precedes its value. Object fields may be ordered differently
    // in the two versions, so use source offsets rather than the visible order.
    pub fn at_source(&self, side: usize, line: usize, column: usize) -> usize {
        let source = &self.source[side];
        let mut offset = source
            .split_inclusive('\n')
            .take(line)
            .map(str::len)
            .sum::<usize>();
        let mut left = column;
        for c in source[offset..].chars() {
            if c == '\n' || left < c.len_utf16() {
                break;
            }
            left -= c.len_utf16();
            offset += c.len_utf8();
        }
        let mut id = 0;
        'descend: loop {
            let node = &self.nodes[id];
            let span = &node.span[side];
            if !self.is_records(id)
                && (offset <= span.start || offset >= span.end.saturating_sub(1))
            {
                return id;
            }
            let mut next = (usize::MAX, id);
            for child in node.children.clone() {
                let value = &self.nodes[child].span[side];
                if value.is_empty() || value.end < offset {
                    continue;
                }
                if value.start <= offset {
                    id = child;
                    continue 'descend;
                }
                next = next.min((value.start, child));
            }
            return next.1;
        }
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

    pub fn append_key(&self, path: &mut String, id: usize, side: usize) {
        use std::fmt::Write;
        path.push('/');
        let node = &self.nodes[id];
        match &node.key {
            Part::Item(at) => write!(path, "{}", at[side]).unwrap(),
            Part::Field(key) if key.contains(['~', '/']) => {
                path.push_str(&key.replace('~', "~0").replace('/', "~1"))
            }
            Part::Field(key) => path.push_str(key),
        }
    }

    pub fn pointer(&self, id: usize) -> String {
        self.pointer_on(id, self.nodes[id].side())
    }

    pub fn pointer_on(&self, id: usize, side: usize) -> String {
        let mut path = String::new();
        for n in self.path(id).into_iter().skip(1) {
            self.append_key(&mut path, n, side);
        }
        path
    }

    // Follow the same field path in a sibling record. A missing field is
    // distinct from a field whose JSON value is null.
    pub fn related(&self, mut item: usize, tail: &[usize]) -> Option<usize> {
        for &field in tail {
            // The caller starts at the innermost array.
            item = self.child(item, &self.nodes[field].key, self.nodes[field].side())?;
        }
        Some(item)
    }

    fn record_id(&self, item: usize, side: usize) -> Option<&str> {
        if !self.raw(item, side).starts_with('{') {
            return None;
        }
        let id = self.nodes[item]
            .children
            .clone()
            .find(|&n| self.nodes[n].field() == Some("id"))?;
        let key = self.raw(id, side);
        array::scalar_id(key).then_some(key)
    }

    pub fn address(&self, id: usize, side: usize) -> (Part, Option<Box<str>>) {
        let n = &self.nodes[id];
        let Part::Item(mut at) = n.key else {
            return (n.key.clone(), None);
        };
        if n.span[1 - side].is_empty() {
            // A single version only has an ordinal. An item known to be
            // absent must never restore as its former neighbour.
            at[1 - side] = if self.compare { u32::MAX } else { at[side] };
        }
        // History should never retain arbitrarily large field values.
        let record = self
            .record_id(id, side)
            .filter(|s| s.len() <= 512)
            .map(Box::from);
        (Part::Item(at), record)
    }

    pub fn reopen(
        &self,
        parent: usize,
        key: &Part,
        side: usize,
        record: Option<&str>,
    ) -> Option<usize> {
        let direct = self.child(parent, key, side);
        let Some(record) = record else { return direct };
        if direct.is_some_and(|id| self.record_id(id, side) == Some(record)) {
            return direct;
        }
        // External edits can shift the selected record in a plain folder
        // too. Search only when the old address no longer matches.
        let mut matches = self
            .items(parent)
            .filter(|&id| self.record_id(id, side) == Some(record));
        let id = matches.next()?;
        matches.next().is_none().then_some(id)
    }

    pub fn identity(&self, id: usize) -> Option<&str> {
        let mut best = None;
        for child in self.nodes[id].children.clone().take(32) {
            let priority = match self.nodes[child].field() {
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
                && self.nodes[id].field().is_none()
                && let Some(v) = self.identity(id)
            {
                return snippet(v);
            }
            let items = self.items(id);
            let (count, unit) = if raw.starts_with('{') {
                (range.len() - items.len(), "key")
            } else {
                let side = self.nodes[id].side();
                let count = items.last().map_or(0, |last| {
                    let n = &self.nodes[last];
                    let Part::Item(at) = n.key else {
                        unreachable!()
                    };
                    at[side] as usize + usize::from(!n.span[side].is_empty())
                });
                (count, "item")
            };
            return format!("{count} {unit}{}", if count == 1 { "" } else { "s" });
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
            false,
            &|| false,
        )
    }
    #[test]
    fn jsonc_tracks_the_original_bytes_and_compares_values() -> Result<()> {
        let raw = "// 前\r\n{ /* ó\n */ \"x\": [\"// ,] 🪶\", /* a */ 4,], } // end";
        let index = parse(raw, r#"{"x":["// ,] 🪶",4]}"#)?;
        assert!(!index.nodes.iter().any(|n| n.changed()));
        assert_eq!(&index.source[0][index.fragment(0, 0)], raw);
        assert_eq!(index.raw(1, 0), r#"["// ,] 🪶", /* a */ 4,]"#);
        assert_eq!(index.raw(2, 0), r#""// ,] 🪶""#);
        assert_eq!(index.raw(3, 0), "4");
        let (before, _) = raw.rsplit_once('4').unwrap();
        let col = before.rsplit('\n').next().unwrap().encode_utf16().count();
        assert_eq!(index.at_source(0, 2, col), 3);
        let duplicate = parse(
            "{}",
            "{\n  \"nested\": {\"x\":1,\n  \"x\" /*hey*/ :\n  2,}}",
        )
        .err()
        .unwrap();
        assert_eq!(input::problem_line(&duplicate), Some((1, 2)));
        assert_eq!(
            duplicate.root_cause().to_string(),
            r#"Duplicate key "x" on line 3"#
        );
        Ok(())
    }

    #[test]
    fn records_ignore_blank_and_comment_lines_and_leave_unequal_replacements_unpaired() -> Result<()>
    {
        let a = "{\"id\":1}\r\n\r\n// x\n{\"id\":2,}\ntrue";
        let b = "/* first */ {\"id\":1,},\n{\"id\":3}, // trailing";
        let t = parse(a, b)?;
        assert!(t.is_records(0));
        assert_eq!(t.nodes[0].children, 1..5);
        assert!(!t.nodes[1].changed());
        assert_eq!(t.nodes[0].changes, 0..3);
        let old = t.at_source(0, 3, 2);
        let new = t.at_source(1, 1, 6);
        assert_ne!(old, new);
        assert_eq!(t.pointer(old), "/1/id");
        assert_eq!(t.pointer(new), "/1/id");
        assert_eq!([t.raw(old, 0), t.raw(old, 1)], ["2", ""]);
        assert_eq!([t.raw(new, 0), t.raw(new, 1)], ["", "3"]);
        assert_eq!(t.raw(3, 0), "true");
        assert_eq!(t.raw(0, 0), a);
        Ok(())
    }

    #[test]
    fn compares_keys_in_source_order_and_keeps_number_spellings() -> Result<()> {
        let t = parse(
            r#"{"z":true,"x/y":[{"~":1234567890123456789012345}],"gone":0}"#,
            r#"{"x/y":[{"~":1234567890123456789012346}],"z":true,"added":0}"#,
        )?;
        assert_eq!(t.pointer(6), "/x~1y/0/~0");
        assert!(t.nodes[6].changed());
        assert!(t.raw(3, 1).is_empty());
        assert!(t.raw(4, 0).is_empty());
        assert_eq!(t.raw(6, 0), "1234567890123456789012345");
        assert!(!parse(r#"{"a":1,"b":2}"#, r#"{ "b":2, "a":1 }"#)?.nodes[0].changed());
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
            false,
            &|| false,
        )?;
        assert_eq!(t.pointer(5), "/0/a/b");
        assert_eq!(t.value(t.related(2, &[4, 5]).unwrap()), "null");
        assert_eq!(t.related(3, &[4, 5]), None);
        assert_eq!(t.summary(2), r#""Sky""#);
        assert!(!t.nodes.iter().any(|n| n.changed()));
        Ok(())
    }
}
