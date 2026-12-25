//! A structural comparison. Keep original scalar spellings (including big
//! integers) and object order. Only visible rows need text layout.
use super::{array, input};
use crate::{document::Side, format::FileInfo};
use anyhow::{Context as _, Result, ensure};
use indexmap::IndexMap;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ops::Range,
    sync::{Arc, Mutex},
};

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
    // The fields that tell the items of an array apart, once it is on screen.
    telling: Mutex<HashMap<usize, Vec<Box<str>>>>,
    // How much work may still go into telling which records are alike.
    budget: usize,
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
        let [a, b] = source.each_ref().map(|s| input::clean(s, cancel));
        let clean = [a.context(Side(0))?, b.context(Side(1))?];
        let clean = clean.each_ref().map(|s| s.as_ref());
        let records = lines || clean.into_iter().any(input::looks_like_lines);
        let mut index = Self {
            source: source.clone(),
            nodes: vec![Node::default()],
            compare,
            source_changed: compare && source[0] != source[1],
            records,
            telling: Default::default(),
            budget: 1 << 27,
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
            let items = array::align(arrays, &mut self.budget)?;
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
        let offset = input::offset(source, line, column);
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

    // Every place with the same fields below any item of the same arrays,
    // in document order. Node ids ascend in that order too.
    pub fn related(&self, id: usize) -> Vec<usize> {
        let mut places = vec![0];
        for &step in &self.path(id)[1..] {
            let key = &self.nodes[step].key;
            places = match key {
                // A field has no index, so either side finds it.
                Part::Field(_) => places
                    .into_iter()
                    .filter_map(|n| self.child(n, key, 1))
                    .collect(),
                Part::Item(_) => places.into_iter().flat_map(|n| self.items(n)).collect(),
            };
        }
        places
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

    // A few words to tell an object in an array from its neighbours: what kind
    // it is, its name, the fields in which this array varies and what it says.
    pub fn identity(&self, id: usize) -> Option<String> {
        if self.nodes[id].field().is_some() || !self.value(id).starts_with('{') {
            return None;
        }
        let parent = self.nodes[id].parent;
        let mut telling = self.telling.lock().unwrap();
        let fields = telling.entry(parent).or_insert_with(|| {
            // Look at neighbours and far apart, but not at every item.
            const SAMPLE: usize = 32;
            let items = self.items(parent);
            let near = items.clone().take(SAMPLE / 2);
            let step = items.len().div_ceil(SAMPLE).max(1);
            let far = items.skip(SAMPLE / 2).step_by(step);
            self.tell_apart(&near.chain(far).collect::<Vec<_>>())
        });
        let mut words = self.words(id, fields);
        if words.is_empty() {
            // It has nothing in common with the others.
            words = self.words(id, &self.tell_apart(&[id]));
        }
        (!words.is_empty()).then_some(words)
    }

    // The fields that tell these objects apart when their kinds and names
    // don't, with the most telling first since a column cuts off the end.
    fn tell_apart(&self, ids: &[usize]) -> Vec<Box<str>> {
        // What each of them says in a field.
        let mut found = IndexMap::<&str, (Telling, Vec<String>)>::new();
        for (i, &id) in ids.iter().enumerate() {
            for child in self.nodes[id].children.clone().take(FIELDS) {
                if let Some(field) = self.nodes[child].field()
                    && let Some(word) = self.word(child, self.nodes[id].side())
                {
                    let (kind, values) = found.entry(field).or_default();
                    *kind = Telling::new(field, &word).max(*kind);
                    values.resize(ids.len(), String::new());
                    values[i] = word;
                }
            }
        }
        for (kind, values) in found.values_mut() {
            // A number that counts the items only repeats their index.
            let mut ahead = Vec::new();
            for (value, &id) in values.iter().zip(ids) {
                if let (Ok(value), Ok(index)) = (value.parse::<f64>(), self.key(id).parse::<f64>())
                {
                    ahead.push(value - index);
                }
            }
            if *kind == Telling::Number && ahead.len() > 2 && ahead.iter().all(|n| *n == ahead[0]) {
                *kind = Telling::Little;
            }
        }
        found.sort_by_key(|_, (kind, _)| *kind);
        let variety = |names: &[String]| {
            let names = names.iter().filter(|name| !name.is_empty());
            names.collect::<HashSet<_>>().len()
        };
        let mut names: Vec<_> = ids.iter().map(|&id| self.words(id, &[])).collect();
        let mut best = variety(&names);
        let bare = best == 0;
        let mut fields = Vec::new();
        for (&field, (kind, values)) in &found {
            if fields.len() == 3 || best == ids.len() {
                break;
            }
            if *kind == Telling::Time && !bare || *kind == Telling::Little && best > 0 {
                continue;
            }
            let longer: Vec<_> = names
                .iter()
                .zip(values)
                .map(|(a, b)| a.clone() + b)
                .collect();
            let count = variety(&longer);
            // A field that is nearly always the same only takes up room.
            if count >= best + (ids.len() / 8).max(1) {
                (names, best) = (longer, count);
                fields.push(field);
            }
        }
        if !fields.is_empty() {
            // The name takes its place among them, or the last if all share it.
            fields.extend(NAMES.iter().filter(|&name| found.contains_key(name)));
            fields.sort_by_key(|field| {
                let (kind, values) = &found[field];
                let variety = variety(values);
                (variety == 1, *kind, Reverse(variety))
            });
        }
        fields.into_iter().map(Box::from).collect()
    }

    fn words(&self, id: usize, fields: &[Box<str>]) -> String {
        let mut words = Vec::new();
        self.describe(id, Some(fields), &mut words);
        words.join(" ")
    }

    // Events often wrap their kind, name and text in a message or payload, so
    // look there when the object itself has no name.
    fn describe(&self, id: usize, fields: Option<&[Box<str>]>, words: &mut Vec<String>) -> bool {
        let node = &self.nodes[id];
        let side = node.side();
        let (mut kinds, mut named) = (false, false);
        let (mut telling, mut prose) = (Vec::new(), None);
        let mut inner = Vec::new();
        for child in node.children.clone().take(FIELDS) {
            let raw = self.raw(child, side);
            let Some(field) = self.nodes[child].field() else {
                break;
            };
            if raw.starts_with('{') {
                inner.push(child);
            } else if raw.starts_with('[') {
                inner.extend(self.items(child).next());
            }
            let Some(mut word) = self.word(child, side) else {
                continue;
            };
            if matches!(field, "message" | "msg" | "text" | "content") {
                prose.get_or_insert(word);
                continue;
            }
            // A bare number needs to say what it counts.
            if word.parse::<f64>().is_ok() {
                word = format!("{field} {word}");
            }
            let name = NAMES.contains(&field);
            let kind = matches!(field, "type" | "kind" | "event" | "role" | "level");
            named |= name;
            kinds |= kind;
            if let Some(place) = fields.and_then(|all| all.iter().position(|f| **f == *field)) {
                telling.push((place, word));
                continue;
            }
            // Don't repeat {"message":{"type":"message"}} or a role that
            // is also the type of the event.
            if (name || kind) && !words.contains(&word) && node.field() != Some(&word) {
                words.push(word);
            }
        }
        let found = kinds || named || prose.is_some();
        if fields.is_none() && !found {
            return false;
        }
        telling.sort_unstable();
        words.extend(telling.into_iter().map(|(_, word)| word));
        if let Some(prose) = prose {
            words.push(prose);
        } else if !named {
            inner.into_iter().any(|n| self.describe(n, None, words));
        }
        found
    }

    // What a string or number says, or the first of several strings.
    fn word(&self, id: usize, side: usize) -> Option<String> {
        let mut raw = self.raw(id, side);
        if raw.starts_with('[') {
            let mut items = self.items(id).map(|n| self.raw(n, side));
            raw = items.find(|raw| !raw.is_empty())?;
            if !raw.starts_with('"') {
                return None;
            }
        }
        (array::scalar_id(raw).then(|| phrase(raw))).filter(|word| !word.is_empty())
    }

    pub fn summary(&self, id: usize) -> String {
        if let Some(words) = self.identity(id) {
            return words;
        }
        let raw = self.value(id);
        if raw.starts_with(['[', '{']) {
            let range = self.nodes[id].children.clone();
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

// The fields of an object that are considered for its name.
const FIELDS: usize = 32;
const NAMES: [&str; 3] = ["name", "title", "label"];

// What a field can say about its object, from the most to the least.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
enum Telling {
    #[default]
    Text,
    Id,
    // Every event has one, so it only names what has no other words.
    Time,
    Number,
    // A hash or the position is better than nothing.
    Little,
}

impl Telling {
    fn new(field: &str, word: &str) -> Self {
        // Letters and digits take turns in a hash or random id.
        let mixed = |run: &str| {
            let same = |a: &u8, b: &u8| a.is_ascii_digit() == b.is_ascii_digit();
            run.as_bytes().chunk_by(same).count() > 3
        };
        if (word.split(|c: char| !c.is_ascii_alphanumeric())).any(mixed) {
            Self::Little
        } else if field == "id" {
            Self::Id
        } else if word.parse::<f64>().is_ok() {
            Self::Number
        } else if word.get(4..5) == Some("-") && word[..4].parse::<u32>().is_ok() {
            Self::Time
        } else {
            Self::Text
        }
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

// The start of a scalar as plain text on one line.
fn phrase(raw: &str) -> String {
    if !raw.starts_with('"') {
        return raw.to_owned();
    }
    let mut end = raw.floor_char_boundary(raw.len().min(512));
    if end == raw.len() {
        end -= 1;
    }
    // The cut can split an escape, and with it a surrogate pair.
    (0..12)
        .map(|n| &raw[..raw.floor_char_boundary(end.saturating_sub(n))])
        .find_map(|s| serde_json::from_str::<String>(&format!("{s}\"")).ok())
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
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
    fn related_values_cross_every_array_on_the_way() -> Result<()> {
        let source = concat!(
            r#"[{"a":[{"b":1}]},{"b":0,"a":[{"b":null},{"c":2},{"b":3}]},"#,
            r#"{"a":{"b":4}},{"a":[]},{"a":[{"b":[5]}]}]"#
        );
        let t = Index::parse(
            [None, Some(source.into())],
            Default::default(),
            "UTF-8",
            false,
            &|| false,
        )?;
        let id = super::super::resolve(&t, "/1/a/2/b", 1).unwrap();
        let related = t.related(id);
        assert!(related.is_sorted());
        let values = related.iter().map(|&n| t.value(n)).collect::<Vec<_>>();
        assert_eq!(values, ["1", "null", "3", "[5]"]);
        assert_eq!(t.related(0), [0]);
        Ok(())
    }

    #[test]
    fn records_are_named_by_what_they_say() -> Result<()> {
        let long = "é".repeat(400) + "\\ud83d\\ude00";
        let cases = [
            (r#"{"name":"Sky","id":3,"on":true}"#, "Sky"),
            (r#"{"on":true,"id":"a\u00e9"}"#, "aé"),
            (
                r#"{"time":1,"level":"warn","msg":"  Slow\n\tquery"}"#,
                "warn Slow query",
            ),
            (
                r#"{"user":{"role":"user","content":"Hi"},"type":"user"}"#,
                "user Hi",
            ),
            (
                r#"{"usage":{"in":1},"message":{"id":"m1","type":"message","role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{"type":"x"}}]},"type":"assistant","slug":"s"}"#,
                "assistant tool_use Bash",
            ),
            (
                r#"{"ts":2,"payload":{"type":"token_count"}}"#,
                "token_count",
            ),
            (r#"{"on":true,"x":1,"y":"two","z":null,"w":4,"v":5}"#, "two"),
            (r#"{"on":true,"list":[1]}"#, "2 keys"),
            (r#"{"name":" ","n":1}"#, "n 1"),
            (&format!(r#"{{"text":"{long}"}}"#), &"é".repeat(255)),
        ];
        for (record, words) in cases {
            let t = parse("[]", &format!("[{record}]"))?;
            assert_eq!(t.summary(1), words);
        }
        // A deleted field describes only the old version.
        let t = parse(
            r#"{"list":[{"id":1,"name":"Old"}]}"#,
            r#"{"list":[{"id":1,"type":"New"}]}"#,
        )?;
        assert_eq!(t.summary(2), "New");
        Ok(())
    }

    #[test]
    fn records_are_told_apart_by_the_fields_that_vary() -> Result<()> {
        let cases: [(&str, &[&str]); 6] = [
            (
                r#"[{"n":3,"label":"Pg","mode":"sync","case":"b1"},{"n":3,"label":"Pg","mode":"async","case":"b2"},
                {"n":3,"label":"Pg","mode":"sync","case":"b3"},{"n":3,"label":"My","mode":"async","case":"b3"}]"#,
                &["b1 sync Pg", "b2 async Pg", "b3 sync Pg", "b3 async My"],
            ),
            (
                r#"[{"at":7,"phase":0,"field":"x","raw":"0x4392b959"},{"at":7,"phase":0,"field":"y","raw":"0x4392b958"},
                {"at":8,"phase":0,"field":"y","raw":"0x4392b957"},{"done":true,"total":9}]"#,
                &["x at 7", "y at 7", "y at 8", "total 9"],
            ),
            (
                r#"[{"sha":"5c72d83bac22370e","paths":["a.gd"]},{"sha":"f0f46af4f3f39f26","paths":["b.gd"]}]"#,
                &["a.gd", "b.gd"],
            ),
            (
                r#"[{"type":"box","name":"A","x":1,"id":4},{"type":"box","name":"A","x":2,"id":5}]"#,
                &["box id 4 A", "box id 5 A"],
            ),
            (
                r#"[{"time":"2026-10-30T20:42:00Z","v":5},{"time":"2026-10-30T20:43:00Z","v":5}]"#,
                &["2026-10-30T20:42:00Z", "2026-10-30T20:43:00Z"],
            ),
            // The rows of a transcript say enough without a time and position.
            (
                r#"[{"time":"2026-10-30T20:42:00Z","n":1,"payload":{"type":"token_count"}},
                {"time":"2026-10-30T20:43:00Z","n":2,"payload":{"type":"token_count"}},
                {"time":"2026-10-30T20:44:00Z","n":3,"payload":{"type":"token_count"}}]"#,
                &["token_count"; 3],
            ),
        ];
        for (source, names) in cases {
            let t = parse("[]", source)?;
            let found: Vec<_> = t.items(0).map(|id| t.summary(id)).collect();
            assert_eq!(found, names);
        }
        Ok(())
    }

    #[test]
    fn changed_records_pair_by_likeness_unless_their_ids_differ() -> Result<()> {
        let pairs = |a: &str, b: &str| -> Result<Vec<_>> {
            let t = parse(a, b)?;
            let at = |id: usize| {
                let Part::Item(at) = t.nodes[id].key else {
                    unreachable!()
                };
                [0, 1].map(|side| (!t.raw(id, side).is_empty()).then_some(at[side]))
            };
            Ok(t.items(0).map(at).collect())
        };
        let [bad, old, new] = [
            r#"{"update":7,"field":"x"}"#,
            r#"{"done":true,"total":9,"fields":{"x":{"bad":1}}}"#,
            r#"{"done":true,"total":9,"fields":{"x":{"bad":0}}}"#,
        ];
        let removed = [[Some(0), None], [Some(1), Some(0)]];
        assert_eq!(pairs(&format!("{bad}\n{old}"), new)?, removed);
        // A record can also go while another arrives.
        assert_eq!(
            pairs(&format!("[{bad},{old}]"), &format!("[{new},{{\"a\":1}}]"))?,
            [removed[0], removed[1], [None, Some(1)]]
        );
        // What all records share doesn't hide which of them is which.
        let list = |records: [&str; 3]| {
            let shared = r#","by":"me","ok":true}"#;
            records
                .map(|r| format!(r#"{{"name":{r}{shared}"#))
                .join("\n")
        };
        assert_eq!(
            pairs(
                &list([r#""a","v":1"#, r#""b","v":2"#, r#""c","v":3"#]),
                &list([r#""d","v":4"#, r#""a","v":5"#, r#""c","v":6"#])
            )?,
            [
                [None, Some(0)],
                [Some(0), Some(1)],
                [Some(1), None],
                [Some(2), Some(2)]
            ]
        );
        // An equal number without any likeness pairs by position.
        assert_eq!(
            pairs(r#"[{"a":1},{"a":2}]"#, r#"[{"a":3},{"a":4}]"#)?,
            [[Some(0), Some(0)], [Some(1), Some(1)]]
        );
        assert_eq!(
            pairs(r#"[0,{"id":1,"a":5,"b":6}]"#, r#"[{"id":2,"a":5,"b":6}]"#)?,
            [[Some(0), None], [Some(1), None], [None, Some(0)]]
        );
        Ok(())
    }
}
