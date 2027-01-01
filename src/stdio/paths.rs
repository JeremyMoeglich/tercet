//! Lists of paths on their way to another computer. Neighbors mostly start
//! alike, so each one only says how much of the last it shares and what
//! follows.
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
use std::collections::{BTreeMap, BTreeSet};

fn shared(last: &str, path: &str) -> usize {
    let same = last.bytes().zip(path.bytes()).take_while(|(a, b)| a == b);
    path.floor_char_boundary(same.count())
}

struct Restored(String);

impl Restored {
    fn next<E: Error>(&mut self, shared: usize, rest: &str) -> Result<String, E> {
        if !self.0.is_char_boundary(shared) {
            return Err(E::custom("Not a list of paths"));
        }
        self.0.truncate(shared);
        self.0.push_str(rest);
        Ok(self.0.clone())
    }
}

/// What can hold a list. A bound on references to it sends the compiler for
/// macOS in circles.
pub trait Paths {
    fn each(&self) -> impl Iterator<Item = &String>;
}
impl Paths for Vec<String> {
    fn each(&self) -> impl Iterator<Item = &String> {
        self.iter()
    }
}
impl Paths for BTreeSet<String> {
    fn each(&self) -> impl Iterator<Item = &String> {
        self.iter()
    }
}

pub mod list {
    use super::*;

    pub fn serialize<C: Paths, S: Serializer>(paths: &C, to: S) -> Result<S::Ok, S::Error> {
        let mut last = "";
        to.collect_seq(paths.each().map(|path| {
            let n = shared(std::mem::replace(&mut last, path), path);
            (n, &path[n..])
        }))
    }

    pub fn deserialize<'de, D, C>(from: D) -> Result<C, D::Error>
    where
        D: Deserializer<'de>,
        C: FromIterator<String>,
    {
        let mut last = Restored(String::new());
        let rows = Vec::<(usize, String)>::deserialize(from)?.into_iter();
        rows.map(|(shared, rest)| last.next(shared, &rest))
            .collect()
    }
}

/// The same with something about each path.
pub mod map {
    use super::*;

    pub fn serialize<V, S>(paths: &BTreeMap<String, V>, to: S) -> Result<S::Ok, S::Error>
    where
        V: Serialize,
        S: Serializer,
    {
        let mut last = "";
        to.collect_seq(paths.iter().map(|(path, about)| {
            let n = shared(std::mem::replace(&mut last, path), path);
            (n, &path[n..], about)
        }))
    }

    pub fn deserialize<'de, D, V>(from: D) -> Result<BTreeMap<String, V>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        let mut last = Restored(String::new());
        let rows = Vec::<(usize, String, V)>::deserialize(from)?.into_iter();
        rows.map(|(shared, rest, about)| Ok((last.next(shared, &rest)?, about)))
            .collect()
    }
}

#[test]
fn a_list_of_paths_says_what_they_share_only_once() {
    #[derive(Serialize, Deserialize, PartialEq, Debug)]
    struct List(#[serde(with = "list")] Vec<String>);
    let long = "crates/scenarios/outputs/render/";
    let names = ["a.avif", "b.avif", "é.avif", "è.avif", "", "b.avif/c"];
    let paths = List(names.map(|name| format!("{long}{name}")).into());
    let text = serde_json::to_string(&paths).unwrap();
    assert_eq!(text.matches(long).count(), 1, "{text}");
    assert_eq!(serde_json::from_str::<List>(&text).unwrap(), paths);
    // Whatever else arrives is an error and not a panic.
    for wrong in [r#"[[1,"a"]]"#, r#"[[0,"é"],[1,"a"]]"#] {
        assert!(serde_json::from_str::<List>(wrong).is_err());
    }
}
