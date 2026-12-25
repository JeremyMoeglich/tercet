/// What a list is narrowed by. Every word has to appear somewhere in an
/// entry, in any order and ignoring case, or nowhere if a ! precedes it.
pub struct Words(Vec<(bool, String)>);

/// A word in lower case and whether it is wanted.
pub fn term(word: &str) -> (bool, String) {
    match word.strip_prefix('!') {
        Some(rest) if !rest.is_empty() => (false, rest.to_lowercase()),
        _ => (true, word.to_lowercase()),
    }
}

impl Words {
    pub fn new(query: &str) -> Self {
        Self(query.split_whitespace().map(term).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn matches<'a>(&self, texts: impl IntoIterator<Item = &'a str>) -> bool {
        if self.is_empty() {
            return true;
        }
        // A word has no spaces, so it can't match across two texts.
        let mut all = String::new();
        for text in texts {
            all.push_str(&text.to_lowercase());
            all.push(' ');
        }
        self.0
            .iter()
            .all(|(wanted, word)| all.contains(word) == *wanted)
    }
}

#[test]
fn words_match_in_any_order_and_text_but_not_across_texts() {
    let row = ["agent/try-7-idea", "Rename the User"];
    for (query, found) in [
        ("", true),
        ("  IDEA agent ", true),
        ("user try-7", true),
        ("agent/try-8", false),
        ("idearename", false),
        ("user cart", false),
        ("user !cart", true),
        ("user !idea", false),
    ] {
        assert_eq!(Words::new(query).matches(row), found, "{query}");
    }
}
