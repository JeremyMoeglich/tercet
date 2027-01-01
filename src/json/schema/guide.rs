//! Look up annotations for the exact path in one side of the document.
//! This is deliberately separate from checking whether an instance is valid.
use super::{Index, Part, short};
use serde_json::Value;

#[derive(Default, Debug)]
pub(super) struct Guide {
    pub title: String,
    pub description: String,
    pub details: Vec<String>,
    pub deprecated: bool,
}

fn alternatives(value: &Value) -> impl Iterator<Item = &Value> {
    value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
        .iter()
}

fn text<'a>(s: &'a Value, key: &str) -> Option<&'a str> {
    s[key].as_str().map(str::trim).filter(|s| !s.is_empty())
}

/// Values to name. The schema has the others.
const CHOICES: usize = 32;

// Do not take a field's description from a different tagged variant.
// Unknown or absent tags are inconclusive. This is not a validator.
fn applies(schema: &Value, data: &Index, id: usize, side: usize) -> bool {
    let Some(properties) = schema["properties"].as_object() else {
        return true;
    };
    if data.nodes[id].children.len() > 256 {
        return true;
    }
    for (name, field) in properties.iter().take(128) {
        if let Some(tag) = field.get("const")
            && let Some(n) = data.child(id, &Part::Field(name.as_str().into()), side)
            && let raw = data.raw(n, side)
            && raw.len() <= 256
            && let Ok(v) = serde_json::from_str::<Value>(raw)
            && v != *tag
        {
            return false;
        }
    }
    true
}

// A schema may refer back to itself or reach the same definition through
// several alternatives. Expand each node at most once per path component.
fn expand<'a>(root: &'a Value, schemas: &mut Vec<&'a Value>, data: &Index, id: usize, side: usize) {
    let mut at = 0;
    while let Some(&node) = schemas.get(at) {
        at += 1;
        let target = text(node, "$ref")
            .and_then(|s| s.strip_prefix('#'))
            .and_then(|p| percent_encoding::percent_decode_str(p).decode_utf8().ok())
            .and_then(|p| root.pointer(&p));
        let all = node["allOf"].as_array().into_iter().flatten();
        let variants = ["anyOf", "oneOf"]
            .into_iter()
            .filter_map(|k| node[k].as_array())
            .flatten()
            .take(128)
            .filter(|s| applies(s, data, id, side));
        for next in target.into_iter().chain(all).chain(variants) {
            if schemas.len() >= 128 {
                return;
            }
            if !schemas.iter().any(|&s| std::ptr::eq(s, next)) {
                schemas.push(next);
            }
        }
    }
}

fn property<'a>(s: &'a Value, name: &str, budget: &mut usize) -> Option<&'a Value> {
    if let Some(value) = s["properties"].get(name) {
        return Some(value);
    }
    if let Some(patterns) = s["patternProperties"].as_object() {
        for (pattern, value) in patterns {
            *budget = budget.checked_sub(1)?;
            if pattern.len() <= 1024
                && name.len() <= 16384
                && regex::RegexBuilder::new(pattern)
                    .size_limit(256 << 10)
                    .build()
                    .is_ok_and(|p| p.is_match(name))
            {
                return Some(value);
            }
        }
    }
    s.get("additionalProperties")
}

impl Guide {
    pub fn empty(&self) -> bool {
        self.title.is_empty() && self.description.is_empty() && self.details.is_empty()
    }

    pub(super) fn lookup(
        root: &Value,
        schema: &Value,
        data: &Index,
        id: usize,
        side: usize,
        implicit: bool,
    ) -> Self {
        let mut schemas = vec![schema];
        let mut required = false;
        let mut patterns = 48;
        for n in data.path(id).into_iter().skip(1) {
            expand(root, &mut schemas, data, data.nodes[n].parent, side);
            required = false;
            schemas = schemas
                .into_iter()
                .filter_map(|s| match &data.nodes[n].key {
                    Part::Field(field) => {
                        required |= s["required"]
                            .as_array()
                            .is_some_and(|keys| keys.iter().any(|k| k == field.as_ref()));
                        property(s, field, &mut patterns)
                    }
                    Part::Item(at) => {
                        let i = at[side] as usize;
                        s["prefixItems"].get(i).or_else(|| {
                            if s["items"].is_array() {
                                s["items"].get(i).or_else(|| s.get("additionalItems"))
                            } else {
                                s.get("items")
                            }
                        })
                    }
                })
                .collect();
            if schemas.is_empty() {
                break;
            }
        }
        expand(root, &mut schemas, data, id, side);
        let first = |key| schemas.iter().find_map(|s| text(s, key));
        let mut parts = vec![];
        let mut choices = vec![];
        for schema in &schemas {
            for ty in alternatives(&schema["type"]).filter_map(Value::as_str) {
                if matches!(
                    ty,
                    "null" | "boolean" | "integer" | "number" | "object" | "array" | "string"
                ) && !parts.contains(&ty)
                {
                    parts.push(ty);
                }
            }
            for item in schema["enum"]
                .as_array()
                .into_iter()
                .flatten()
                .chain(schema.get("const"))
            {
                if item.is_string() && !schema["type"].is_string() && !parts.contains(&"string") {
                    parts.push("string");
                }
                let name = short(&item.to_string(), 64);
                if !choices.contains(&name) {
                    choices.push(name);
                }
            }
        }
        let mut title = Vec::new();
        if let Some(s) = first("title") {
            title.push(short(s, 100));
        }
        if !parts.is_empty() {
            title.push(parts.join(" or "));
        }
        let deprecated = schemas.iter().any(|s| s["deprecated"] == true)
            || first("deprecationMessage").is_some();
        if required {
            title.push("required".into());
        }
        if deprecated {
            title.push("deprecated".into());
        }
        let title = title.join(" · ");
        let description = first("deprecationMessage")
            .or_else(|| first("description"))
            .or_else(|| first("markdownDescription"))
            .map(|d| {
                if implicit {
                    d.split("\n\nDefault:").next().unwrap_or(d)
                } else {
                    d
                }
            })
            .map(|d| short(d, 600))
            .unwrap_or_default();
        let mut details = vec![];
        if !choices.is_empty() {
            let more = choices.len().saturating_sub(CHOICES);
            choices.truncate(CHOICES);
            let more = match more {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            details.push(format!("Values   {}{more}", choices.join(", ")));
        }
        if !implicit && let Some(v) = schemas.iter().find_map(|s| s.get("default")) {
            details.push(format!("Default   {}", short(&v.to_string(), 130)));
        }
        Self {
            title,
            description,
            details,
            deprecated,
        }
    }
}
