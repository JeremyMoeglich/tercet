//! What a reference does with the name it points at. A language server finds
//! the references. The syntax around each one tells a call from a mention and
//! a write from a read, so nothing here resolves names or types.
use crate::language::Language;
use serde::{Deserialize, Serialize};
use std::ops::ControlFlow;
use tree_sitter::{Node, ParseOptions, Parser, Range, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Function,
    Type,
    Field,
    Variant,
    Value,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Type => "type",
            Self::Field => "field",
            Self::Variant => "variant",
            Self::Value => "value",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Role {
    Call,
    Construct,
    Implement,
    Write,
    Read,
    Mention,
    Import,
}

#[derive(Serialize, Deserialize)]
pub struct Member {
    pub name: String,
    pub kind: Kind,
    pub line: usize,
    pub column: usize,
}

pub struct Declaration {
    pub kind: Kind,
    pub name: String,
    pub line: usize,
    pub column: usize,
    // Fields, enum variants and the fields of those variants.
    pub members: Vec<Member>,
    // The one that was asked about, if it wasn't the type itself.
    pub member: Option<usize>,
}

pub struct Usage {
    pub role: Role,
    // The function or declaration around the reference.
    pub within: String,
    pub test: bool,
    // Every field of one literal shares the position of that literal.
    pub site: (usize, usize),
    // The last line of the call, literal or implementation it is part of.
    pub end: usize,
    // A Rust method called on the value. Its receiver type decides whether
    // the call can change the value, which only the server knows.
    pub method: Option<(usize, usize)>,
}

pub struct Source<'a> {
    text: &'a str,
    lines: Vec<usize>,
    rust: bool,
    tree: Tree,
}

/// What a node declares, such as a function.
pub struct Declared<'a, 't> {
    pub word: &'a str,
    pub name: &'a str,
    pub node: Node<'t>,
}

impl Declared<'_, '_> {
    // A type gives its name to the functions in it.
    pub fn owns(&self) -> bool {
        matches!(self.word, "impl" | "trait" | "interface" | "class")
    }

    // A value is local to the function that has it.
    pub fn value(&self) -> bool {
        matches!(self.word, "const" | "static" | "let" | "var")
    }
}

fn grammar(language: Language) -> Option<tree_sitter::Language> {
    let grammar = match language.0 {
        "Rust" => tree_sitter_rust::LANGUAGE,
        "TypeScript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
        "TSX" | "JavaScript" | "JSX" => tree_sitter_typescript::LANGUAGE_TSX,
        _ => return None,
    };
    Some(grammar.into())
}

pub fn reads(language: Language) -> bool {
    grammar(language).is_some()
}

fn parser(language: Language) -> Option<Parser> {
    let mut parser = Parser::new();
    parser.set_language(&grammar(language)?).ok()?;
    Some(parser)
}

fn is(node: Node, field: &str, child: Node) -> bool {
    node.child_by_field_name(field) == Some(child)
}

fn children(node: Node) -> impl Iterator<Item = Node> {
    (0..node.child_count()).filter_map(move |i| node.child(i))
}

fn above(node: Node) -> impl Iterator<Item = Node> {
    std::iter::successors(node.parent(), |n| n.parent())
}

fn declares_type(node: Node) -> bool {
    matches!(
        node.kind(),
        "struct_item"
            | "union_item"
            | "enum_item"
            | "trait_item"
            | "type_item"
            | "interface_declaration"
            | "type_alias_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "enum_declaration"
    )
}

impl<'a> Source<'a> {
    pub fn parse(language: Language, text: &'a str) -> Option<Self> {
        Self::parse_until(language, text, || false)
    }

    pub fn parse_until(
        language: Language,
        text: &'a str,
        cancel: impl Fn() -> bool,
    ) -> Option<Self> {
        let mut progress = |_: &_| match cancel() {
            true => ControlFlow::Break(()),
            false => ControlFlow::Continue(()),
        };
        let tree = parser(language)?.parse_with_options(
            &mut |at, _| text.as_bytes().get(at..).unwrap_or_default(),
            None,
            Some(ParseOptions::new().progress_callback(&mut progress)),
        )?;
        Some(Self {
            text,
            lines: std::iter::once(0)
                .chain(text.match_indices('\n').map(|(i, _)| i + 1))
                .collect(),
            rust: language.0 == "Rust",
            tree,
        })
    }

    // Servers count UTF-16 units and the parser counts bytes.
    fn byte(&self, line: usize, column: usize) -> Option<usize> {
        let start = *self.lines.get(line)?;
        let mut units = 0;
        self.text[start..]
            .char_indices()
            .find(|(_, c)| {
                let here = units >= column;
                units += c.len_utf16();
                here
            })
            .map(|(i, _)| start + i)
    }

    pub fn position(&self, node: Node) -> (usize, usize) {
        let line = node.start_position().row;
        let before = &self.text[self.lines[line]..node.start_byte()];
        (line, before.encode_utf16().count())
    }

    /// Whether nobody wrote this line by hand or could read it.
    pub fn minified(&self, line: usize) -> bool {
        let end = self.lines.get(line + 1).copied();
        end.unwrap_or(self.text.len()) - self.lines[line] > 4096
    }

    pub fn root(&self) -> Node<'_> {
        self.tree.root_node()
    }

    pub fn text(&self, node: Node) -> &'a str {
        &self.text[node.byte_range()]
    }

    fn name(&self, node: Node) -> &'a str {
        node.child_by_field_name("name")
            .map_or("", |n| self.text(n))
    }

    /// What the name at this position declares. A field or variant leads to
    /// the type that has it.
    pub fn declaration(&self, line: usize, column: usize) -> Option<Declaration> {
        let name = self.node((line, column))?;
        let node = name.parent()?;
        let declares = is(node, "name", name) || is(node, "key", name);
        if let Some(outer) = above(name).find(|n| declares_type(*n)) {
            let own = outer == node && declares;
            let members = self.members_of(outer);
            let here = self.position(name);
            let member = members.iter().position(|m| (m.line, m.column) == here);
            if (own || member.is_some())
                && let Some(title) = outer.child_by_field_name("name")
            {
                let (line, column) = self.position(title);
                return Some(Declaration {
                    kind: Kind::Type,
                    name: self.text(title).into(),
                    line,
                    column,
                    members,
                    member: member.filter(|_| !own),
                });
            }
        }
        let kind = match node.kind() {
            _ if !declares => return None,
            "function_item"
            | "function_signature_item"
            | "function_declaration"
            | "function_signature"
            | "generator_function_declaration"
            | "method_definition"
            | "method_signature"
            | "abstract_method_signature" => Kind::Function,
            "variable_declarator" if function_value(node) => Kind::Function,
            "field_declaration" | "property_signature" | "public_field_definition" | "pair" => {
                Kind::Field
            }
            _ => Kind::Value,
        };
        Some(Declaration {
            kind,
            name: self.text(name).into(),
            line,
            column,
            members: vec![],
            member: None,
        })
    }

    pub fn members_of(&self, node: Node) -> Vec<Member> {
        let mut members = vec![];
        if declares_type(node) {
            for part in children(node) {
                self.members(part, "", &mut members);
            }
        }
        members
    }

    // Stop at each member. An object type nested in a field has its own fields.
    fn members(&self, node: Node, parent: &str, out: &mut Vec<Member>) {
        let (name, kind) = match node.kind() {
            "field_declaration" | "property_signature" | "public_field_definition" => {
                (node.child_by_field_name("name"), Kind::Field)
            }
            "enum_variant" => (node.child_by_field_name("name"), Kind::Variant),
            "enum_assignment" => (node.child_by_field_name("name"), Kind::Variant),
            "required_parameter" | "optional_parameter" if property(node) => {
                (node.child_by_field_name("pattern"), Kind::Field)
            }
            "property_identifier" if node.parent().is_some_and(|p| p.kind() == "enum_body") => {
                (Some(node), Kind::Variant)
            }
            "method_definition" if self.name(node) != "constructor" => return,
            "statement_block" | "type_parameters" | "function_type" | "method_signature" => return,
            _ => {
                for part in children(node) {
                    self.members(part, parent, out);
                }
                return;
            }
        };
        let Some(name) = name else { return };
        let label = self.text(name);
        let label = if parent.is_empty() {
            label.to_owned()
        } else {
            format!("{parent}.{label}")
        };
        let (line, column) = self.position(name);
        out.push(Member {
            name: label.clone(),
            kind,
            line,
            column,
        });
        if node.kind() == "enum_variant"
            && let Some(body) = node.child_by_field_name("body")
        {
            self.members(body, &label, out);
        }
    }

    fn node(&self, (line, column): (usize, usize)) -> Option<Node<'_>> {
        let at = self.byte(line, column)?;
        self.tree.root_node().descendant_for_byte_range(at, at + 1)
    }

    /// Whether this both reads a variable and sets a field, as in `{ size }`.
    pub fn shorthand(&self, at: (usize, usize)) -> bool {
        self.node(at).is_some_and(|n| {
            n.kind() == "shorthand_property_identifier"
                || (n.parent()).is_some_and(|p| p.kind() == "shorthand_field_initializer")
        })
    }

    /// The function or declaration around a position.
    pub fn around(&self, at: (usize, usize)) -> Option<String> {
        self.node(at).map(|n| self.within(n))
    }

    /// The braces that hold a declaration, or the whole file. A name stands
    /// for one thing there, even in overloads. A constructor belongs with the
    /// class it makes.
    pub fn scope(&self, at: (usize, usize)) -> Option<usize> {
        let name = self.node(at)?;
        above(name)
            .filter(|n| n.parent().is_none() || self.text(*n).starts_with('{'))
            .nth(usize::from(self.text(name) == "constructor"))
            .map(|n| n.start_byte())
    }

    /// `variants` lists the enum variants that are looked up on their own.
    pub fn usage(
        &self,
        (line, column): (usize, usize),
        kind: Kind,
        variants: &[&str],
    ) -> Option<Usage> {
        let at = self.byte(line, column)?;
        let around = self.node((line, column))?;
        // Macro arguments are bare tokens. Read them as ordinary code.
        let mut tree = self.tree.clone();
        let mut pattern = false;
        for _ in 0..8 {
            let node = tree.root_node().descendant_for_byte_range(at, at + 1)?;
            let Some((inner, matched)) = self.argument(node) else {
                break;
            };
            tree = inner;
            pattern |= matched;
        }
        let node = tree.root_node().descendant_for_byte_range(at, at + 1)?;
        let (mut role, site, method) = if self.rust {
            self.rust(node, kind, variants)?
        } else {
            self.script(node, kind)?
        };
        if pattern && role == Role::Construct {
            role = Role::Read;
        }
        Some(Usage {
            role,
            within: self.within(around),
            test: above(around)
                .any(|n| n.kind() == "mod_item" && matches!(self.name(n), "tests" | "test")),
            site: self.position(site),
            end: site.end_position().row,
            method: method.map(|n| self.position(n)),
        })
    }

    fn argument(&self, node: Node) -> Option<(Tree, bool)> {
        let call = above(node).find(|n| n.kind() == "macro_invocation")?;
        let tokens = children(call).find(|n| n.kind() == "token_tree")?;
        if !tokens.byte_range().contains(&node.start_byte()) {
            return None;
        }
        let parts: Vec<_> = children(tokens).collect();
        let inner = parts.get(1..parts.len().checked_sub(1)?)?;
        let split = |n: &Node| matches!(self.text(*n), "," | ";" | "=>");
        let (index, part) = inner.split(split).enumerate().find(|(_, p)| {
            p.first()
                .is_some_and(|n| n.start_byte() <= node.start_byte())
                && p.last().is_some_and(|n| n.end_byte() >= node.end_byte())
        })?;
        let (first, last) = (part.first()?, part.last()?);
        let mut parser = parser(Language("Rust"))?;
        parser
            .set_included_ranges(&[Range {
                start_byte: first.start_byte(),
                end_byte: last.end_byte(),
                start_point: first.start_position(),
                end_point: last.end_position(),
            }])
            .ok()?;
        let name = call.child_by_field_name("macro")?;
        Some((
            parser.parse(self.text, None)?,
            index > 0 && self.text(name).ends_with("matches"),
        ))
    }

    fn rust<'t>(&self, node: Node<'t>, kind: Kind, variants: &[&str]) -> Option<Answer<'t>> {
        let parent = node.parent()?;
        for n in above(node) {
            match n.kind() {
                "use_declaration" => return Some((Role::Import, node, None)),
                "attribute_item" => return Some((Role::Mention, node, None)),
                _ => (),
            }
        }
        match parent.kind() {
            _ if node.kind().ends_with("comment") => return Some((Role::Mention, node, None)),
            "field_initializer" if is(parent, "field", node) => {
                return Some((Role::Construct, literal(parent), None));
            }
            "shorthand_field_initializer" if kind == Kind::Field => {
                return Some((Role::Construct, literal(parent), None));
            }
            "field_pattern" if is(parent, "name", node) => {
                let writes = children(parent).any(|n| n.kind() == "ref")
                    && children(parent).any(|n| n.kind() == "mutable_specifier");
                let role = if writes { Role::Write } else { Role::Read };
                return Some((role, node, None));
            }
            _ => (),
        }
        // The whole path or field access stands for the name at its end.
        let mut e = node;
        while let Some(p) = e.parent() {
            let whole = match p.kind() {
                "scoped_identifier" | "scoped_type_identifier" => {
                    if is(p, "path", e) {
                        let next = p.child_by_field_name("name").map(|n| self.text(n));
                        if kind == Kind::Type && next.is_some_and(|n| variants.contains(&n)) {
                            return None;
                        }
                        return Some((Role::Mention, node, None));
                    }
                    true
                }
                "field_expression" => is(p, "field", e),
                "generic_function" => is(p, "function", e),
                "generic_type" | "generic_type_with_turbofish" => is(p, "type", e),
                _ => false,
            };
            if !whole {
                break;
            }
            e = p;
        }
        let p = e.parent()?;
        let owned = matches!(kind, Kind::Type | Kind::Variant);
        match p.kind() {
            "impl_item" if is(p, "trait", e) => return Some((Role::Implement, p, None)),
            // Such as a method of a trait, declared there and written in each impl.
            "function_signature_item" if is(p, "name", e) => {
                return Some((Role::Mention, node, None));
            }
            "function_item" | "const_item" | "type_item" if is(p, "name", e) => {
                let owner = above(p).find(|n| matches!(n.kind(), "impl_item" | "trait_item"));
                let role = match owner.map(|n| n.kind()) {
                    Some("impl_item") => Role::Implement,
                    _ => Role::Mention,
                };
                return Some((role, p, None));
            }
            "struct_expression" if is(p, "name", e) => return Some((Role::Construct, p, None)),
            "struct_pattern" | "tuple_struct_pattern" if is(p, "type", e) => {
                return Some((Role::Read, node, None));
            }
            "call_expression" if is(p, "function", e) => {
                let role = if owned { Role::Construct } else { Role::Call };
                return Some((role, p, None));
            }
            "match_pattern" if is(p, "condition", e) => (),
            k if k.ends_with("_pattern") || is(p, "pattern", e) => {
                return Some((Role::Read, node, None));
            }
            "binary_expression" if kind == Kind::Variant && comparison(p) => {
                return Some((Role::Read, node, None));
            }
            _ => (),
        }
        if owned {
            let value = kind == Kind::Variant || node.kind() == "identifier";
            let role = if value {
                Role::Construct
            } else {
                Role::Mention
            };
            return Some((role, e, None));
        }
        if kind == Kind::Function {
            return Some((Role::Read, node, None));
        }
        // Rust owns nested values, so changing a part changes the whole.
        while let Some(p) = e.parent() {
            match p.kind() {
                "field_expression" if is(p, "value", e) => {
                    if p.parent()
                        .is_some_and(|c| c.kind() == "call_expression" && is(c, "function", p))
                    {
                        return Some((Role::Read, node, p.child_by_field_name("field")));
                    }
                }
                "index_expression" if p.child(0) == Some(e) => (),
                "unary_expression" if p.child(0).is_some_and(|op| op.kind() == "*") => (),
                "parenthesized_expression" => (),
                "assignment_expression" | "compound_assignment_expr" if is(p, "left", e) => {
                    return Some((Role::Write, node, None));
                }
                "reference_expression" if children(p).any(|n| n.kind() == "mutable_specifier") => {
                    return Some((Role::Write, node, None));
                }
                _ => break,
            }
            e = p;
        }
        Some((Role::Read, node, None))
    }

    fn script<'t>(&self, node: Node<'t>, kind: Kind) -> Option<Answer<'t>> {
        let parent = node.parent()?;
        for n in above(node) {
            match n.kind() {
                "import_statement" | "export_specifier" => {
                    return Some((Role::Import, node, None));
                }
                // The opening tag already stands for the element.
                "jsx_closing_element" => return None,
                // Such as `Point["x"]` in a type.
                "lookup_type" => return Some((Role::Mention, node, None)),
                "statement_block" | "program" => break,
                _ => (),
            }
        }
        let mention = Some((Role::Mention, node, None));
        let read = Some((Role::Read, node, None));
        match (node.kind(), parent.kind()) {
            ("comment", _) | (_, "type_query" | "nested_identifier" | "nested_type_identifier") => {
                return mention;
            }
            ("type_identifier", _) | (_, "extends_clause") => {
                let generic = parent.kind() == "generic_type" && is(parent, "name", node);
                let clause = if generic { parent.parent()? } else { parent };
                let heritage = match clause.kind() {
                    "extends_type_clause" | "implements_clause" => true,
                    "extends_clause" => is(clause, "value", node),
                    _ => false,
                };
                if !heritage {
                    return mention;
                }
                let owner = above(clause).find(|n| n.kind() != "class_heritage")?;
                return Some((Role::Implement, owner, None));
            }
            ("shorthand_property_identifier", _) if kind != Kind::Field => return read,
            ("shorthand_property_identifier", _) => {
                return Some((Role::Construct, parent, None));
            }
            (_, "pair" | "method_definition")
                if kind == Kind::Function
                    && parent.parent()?.kind() == "object"
                    && (is(parent, "key", node) || is(parent, "name", node)) =>
            {
                return Some((Role::Implement, parent, None));
            }
            (_, "pair") if is(parent, "key", node) => {
                return Some((Role::Construct, parent.parent()?, None));
            }
            (_, "method_definition") if parent.parent()?.kind() == "object" => {
                return Some((Role::Construct, parent.parent()?, None));
            }
            (_, "jsx_attribute") => {
                return Some((Role::Construct, parent.parent()?, None));
            }
            (_, "method_definition") if is(parent, "name", node) => {
                return Some((Role::Implement, parent, None));
            }
            (_, "public_field_definition")
                if kind == Kind::Function && is(parent, "name", node) =>
            {
                return Some((Role::Implement, parent, None));
            }
            // A type restating a member of another.
            (
                _,
                "public_field_definition"
                | "property_signature"
                | "method_signature"
                | "abstract_method_signature",
            ) if is(parent, "name", node) => {
                return mention;
            }
            ("shorthand_property_identifier_pattern", _) => return read,
            (_, "pair_pattern") if is(parent, "key", node) => return read,
            _ => (),
        }
        let mut e = node;
        if parent.kind() == "member_expression" && is(parent, "property", node) {
            e = parent;
        }
        let mut element = false;
        while let Some(p) = e.parent() {
            match p.kind() {
                "non_null_expression"
                | "parenthesized_expression"
                | "as_expression"
                | "satisfies_expression" => (),
                "subscript_expression" if is(p, "object", e) => element = true,
                "assignment_expression" | "augmented_assignment_expression" if is(p, "left", e) => {
                    return Some((Role::Write, node, None));
                }
                "for_in_statement" if is(p, "left", e) => {
                    return Some((Role::Write, node, None));
                }
                "update_expression" => return Some((Role::Write, node, None)),
                "unary_expression"
                    if p.child_by_field_name("operator")
                        .is_some_and(|op| op.kind() == "delete") =>
                {
                    return Some((Role::Write, node, None));
                }
                "call_expression" if is(p, "function", e) && !element => {
                    return Some((Role::Call, p, None));
                }
                "new_expression" if is(p, "constructor", e) => {
                    return Some((Role::Construct, p, None));
                }
                "jsx_opening_element" | "jsx_self_closing_element" if is(p, "name", e) => {
                    return Some((Role::Call, p, None));
                }
                "member_expression" if is(p, "object", e) => {
                    let method = p.child_by_field_name("property")?;
                    let changes = MUTATORS.contains(&self.text(method))
                        && p.parent()
                            .is_some_and(|c| c.kind() == "call_expression" && is(c, "function", p));
                    let role = if changes { Role::Write } else { Role::Read };
                    return Some((role, node, None));
                }
                _ => break,
            }
            e = p;
        }
        if kind == Kind::Type { mention } else { read }
    }

    pub fn declared<'t>(&self, node: Node<'t>) -> Option<Declared<'a, 't>> {
        let word = match node.kind() {
            "function_item"
            | "function_signature_item"
            | "function_declaration"
            | "generator_function_declaration"
            | "function_signature" => "function",
            "method_definition" | "method_signature" | "abstract_method_signature" => "method",
            "public_field_definition" if function_value(node) => "method",
            "public_field_definition" => "field",
            "variable_declarator" if function_value(node) => "function",
            "variable_declarator" => self.text(node.parent()?.child(0)?),
            "const_item" => "const",
            "static_item" => "static",
            "struct_item" => "struct",
            "union_item" => "union",
            "enum_item" | "enum_declaration" => "enum",
            "trait_item" => "trait",
            "type_item" | "type_alias_declaration" => "type",
            "class_declaration" | "abstract_class_declaration" => "class",
            "interface_declaration" => "interface",
            "macro_definition" => "macro",
            "mod_item" => "module",
            "internal_module" | "module" => "namespace",
            "impl_item" => {
                let node = node.child_by_field_name("type")?;
                let name = self.text(node).split('<').next()?;
                return Some(Declared {
                    word: "impl",
                    name,
                    node,
                });
            }
            "call_expression" => {
                let node = self.test_name(node)?;
                let name = self.text(node);
                return Some(Declared {
                    word: "test",
                    name,
                    node,
                });
            }
            _ => return None,
        };
        let node = node.child_by_field_name("name")?;
        // Destructuring can span lines.
        let name = self.text(node).lines().next()?;
        Some(Declared { word, name, node })
    }

    /// The name of something in a type.
    pub fn qualified(&self, owner: Option<&str>, name: &str) -> String {
        let dot = if self.rust { "::" } else { "." };
        owner.map_or_else(|| name.into(), |owner| format!("{owner}{dot}{name}"))
    }

    fn within(&self, node: Node) -> String {
        let mut inner: Option<Declared> = None;
        for n in above(node) {
            let outer = self.declared(n);
            match &inner {
                Some(d) if function(n) && !d.value() => break,
                Some(d) if !function(n) => {
                    if let Some(owner) = outer.filter(Declared::owns) {
                        return self.qualified(Some(owner.name), d.name);
                    }
                }
                _ => inner = outer,
            }
        }
        inner.map_or_else(String::new, |d| d.name.into())
    }

    fn test_name<'t>(&self, call: Node<'t>) -> Option<Node<'t>> {
        let function = self.text(call.child_by_field_name("function")?);
        if !matches!(function.split('.').next(), Some("test" | "it" | "describe")) {
            return None;
        }
        let title = call.child_by_field_name("arguments")?.named_child(0)?;
        matches!(title.kind(), "string" | "template_string").then_some(title)
    }
}

type Answer<'t> = (Role, Node<'t>, Option<Node<'t>>);

// Built-in methods that change an array, map, set or similar collection.
const MUTATORS: [&str; 12] = [
    "push",
    "pop",
    "shift",
    "unshift",
    "splice",
    "sort",
    "reverse",
    "fill",
    "copyWithin",
    "set",
    "add",
    "delete",
];

// `constructor(readonly size: number)` declares a field.
fn property(parameter: Node) -> bool {
    children(parameter).any(|n| matches!(n.kind(), "accessibility_modifier" | "readonly"))
}

fn function_value(declarator: Node) -> bool {
    (declarator.child_by_field_name("value")).is_some_and(function)
}

/// Whether what is declared in here is out of reach for the rest of the file.
pub fn function(node: Node) -> bool {
    matches!(
        node.kind(),
        "function_item"
            | "closure_expression"
            | "function_declaration"
            | "generator_function_declaration"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
            | "generator_function"
    )
}

/// Whether this is the title of a test. It has no uses and can contain dots.
pub fn title(name: &str) -> bool {
    name.starts_with(['"', '\'', '`'])
}

fn comparison(node: Node) -> bool {
    node.child_by_field_name("operator")
        .is_some_and(|op| matches!(op.kind(), "==" | "!="))
}

// A field initializer sits in the braces of its literal.
fn literal(field: Node) -> Node {
    above(field)
        .find(|n| n.kind() == "struct_expression")
        .unwrap_or(field)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mark each reference with ‹name› and list what it does.
    fn roles(language: &'static str, marked: &str, kind: Kind) -> Vec<(Role, String)> {
        let text = marked.replace(['‹', '›'], "");
        let source = Source::parse(Language(language), &text).unwrap();
        let mut found = vec![];
        for (n, line) in marked.lines().enumerate() {
            for (at, _) in line.match_indices('‹') {
                let column = line[..at].replace(['‹', '›'], "").encode_utf16().count();
                if let Some(u) = source.usage((n, column), kind, &["Move"]) {
                    found.push((u.role, u.within));
                }
            }
        }
        found
    }

    fn only(language: &'static str, marked: &str, kind: Kind) -> Vec<Role> {
        roles(language, marked, kind)
            .into_iter()
            .map(|r| r.0)
            .collect()
    }

    #[test]
    fn typescript_fields_are_set_changed_and_read() {
        use Role::*;
        let text = "const p: Point = { ‹x›: 1, /*🪶*/ ‹x› };
p.‹x› = 3; p.‹x› += 1; p.‹x›++; delete p.‹x›; p!.‹x›![0] = 1; p.‹x›.push(1);
const { ‹x›, ‹x›: other } = p; use(p.‹x›); p.‹x›.map(f); p.‹x›.deep = 1; p.‹x›();
type X = Point[\"‹x›\"]; seen[p.‹x›] = 1;";
        assert_eq!(
            only("TypeScript", text, Kind::Field),
            [
                Construct, Construct, Write, Write, Write, Write, Write, Write, Read, Read, Read,
                Read, Read, Call, Mention, Read
            ]
        );
    }

    #[test]
    fn a_shorthand_in_a_literal_is_no_pattern() {
        for (language, text) in [
            ("TypeScript", "f({ size }); const { size } = { size: 1 };"),
            (
                "Rust",
                "fn f() { P { size }; let P { size } = P { size: 1 }; }",
            ),
        ] {
            let source = Source::parse(Language(language), text).unwrap();
            let names = text.match_indices("size").map(|(at, _)| (0, at));
            let found: Vec<_> = names.map(|at| source.shorthand(at)).collect();
            assert_eq!(found, [true, false, false], "{language}");
        }
    }

    #[test]
    fn callers_carry_the_function_around_them() {
        let text = "import { ‹make› } from './a';
class K { run() { return list.map(() => ‹make›(2)); } }
export const arrow = () => ‹make›?.(4);
test('it works', () => { ‹make›(1); });
const via = [1].map(‹make›);
export { ‹make› };
const el = <‹make›></‹make›>;";
        let found = roles("TSX", text, Kind::Function);
        let found: Vec<_> = found.iter().map(|(r, w)| (*r, w.as_str())).collect();
        assert_eq!(
            found,
            [
                (Role::Import, ""),
                (Role::Call, "K.run"),
                (Role::Call, "arrow"),
                (Role::Call, "'it works'"),
                (Role::Read, "via"),
                (Role::Import, ""),
                (Role::Call, "el"),
            ]
        );
    }

    #[test]
    fn rust_types_fields_and_variants() {
        use Role::*;
        let text = "use crate::‹P›;
impl ‹P› { fn new() -> ‹Self› { ‹Self› { x } } }
fn f(p: &‹P›) { let ‹P› { x } = p; vec![1, ‹P› { x: 1 }]; ‹P›::new(); ‹P›(1); E::Move; ‹E›::Move; }";
        assert_eq!(
            only("Rust", text, Kind::Type),
            [
                Import, Mention, Mention, Construct, Mention, Read, Construct, Mention, Construct
            ]
        );
        let text =
            "fn f() { P { ‹x› }; P { ‹x›: 1 }; p.‹x› = 1; p.‹x› += 1; &mut p.‹x›; p.‹x›.y[0] = 2;
*p.‹x› = 1; &p.‹x›; let P { ‹x›, .. } = p; let P { ref mut ‹x› } = p; println!(\"{}\", p.‹x›);
assert_eq!(a, P { ‹x›: vec![p.‹x›] }); }";
        assert_eq!(
            only("Rust", text, Kind::Field),
            [
                Construct, Construct, Write, Write, Write, Write, Write, Read, Read, Write, Read,
                Construct, Read
            ]
        );
        let text = "fn f() { E::‹Say›(1); E::‹Say› { by }; g(E::‹Say›); if e == E::‹Say› {}
match e { E::‹Say›(n) | E::‹Say› => 1 } matches!(e, E::‹Say›(_)); if let E::‹Say› { by } = e {} }";
        assert_eq!(
            only("Rust", text, Kind::Variant),
            [
                Construct, Construct, Construct, Read, Read, Read, Read, Read
            ]
        );
    }

    #[test]
    fn implementations_are_told_from_mentions() {
        use Role::*;
        let text = "impl a::‹Go›<u8> for ‹S› { fn x(g: &dyn ‹Go›) {} } trait B: ‹Go› {}";
        assert_eq!(
            only("Rust", text, Kind::Type),
            [Implement, Mention, Mention, Mention]
        );
        let text = "impl Go for S { fn ‹go›(&self) { self.‹go›(); f(S::‹go›) } }
trait Go { fn ‹go›(&self); }";
        let found = roles("Rust", text, Kind::Function);
        assert_eq!(found[0], (Implement, "S::go".into()));
        assert_eq!(
            found[1..].iter().map(|r| r.0).collect::<Vec<_>>(),
            [Call, Read, Mention]
        );
        let text = "class A extends ‹B›<‹B›> implements ‹B›, C<‹B›> {}
interface D extends ‹B›<1>, ‹B› { b: ‹B› }";
        assert_eq!(
            only("TypeScript", text, Kind::Type),
            [
                Implement, Mention, Implement, Mention, Implement, Implement, Mention
            ]
        );
        let text = "class A { ‹go›() {} } class B { ‹go› = () => {} }
const c: Go = { ‹go›() {} }; const d: Go = { ‹go›: () => {} };
interface E extends Go { ‹go›(): void }";
        assert_eq!(
            only("TypeScript", text, Kind::Function),
            [Implement, Implement, Implement, Implement, Mention]
        );
    }

    // What spans lines is changed as a whole.
    #[test]
    fn a_use_ends_with_its_call_or_body() {
        let text = "impl Go for S {\n fn go(&self) {\n  other(\n1,\n  );\n }\n}";
        let source = Source::parse(Language("Rust"), text).unwrap();
        let end = |at, kind| source.usage(at, kind, &[]).unwrap().end;
        assert_eq!(end((0, 5), Kind::Type), 6);
        assert_eq!(end((1, 4), Kind::Function), 5);
        assert_eq!(end((2, 2), Kind::Function), 4);
    }

    #[test]
    fn a_rust_method_is_left_to_the_server() {
        let text = "impl K<T> { fn go(&mut self) { self.a.tags.push(1); } }";
        let source = Source::parse(Language("Rust"), text).unwrap();
        let usage = source.usage((0, 38), Kind::Field, &[]).unwrap();
        assert_eq!(usage.within, "K::go");
        assert_eq!(usage.method, Some((0, 43)));
    }

    #[test]
    fn a_member_leads_to_its_type() {
        let owner = |language, text: &str| {
            let at = text.find('‹').unwrap();
            let source = text.replace('‹', "");
            let source = Source::parse(Language(language), &source).unwrap();
            let found = source.declaration(0, at).unwrap();
            let member = found.member.map(|m| found.members[m].name.clone());
            (found.name, member)
        };
        let some = |name: &str, member: &str| (name.to_owned(), Some(member.to_owned()));
        for (language, text, expected) in [
            ("Rust", "struct S { a: u8, ‹b: u8 }", some("S", "b")),
            ("Rust", "enum E { A, ‹B(u8) }", some("E", "B")),
            ("Rust", "enum E { A { ‹x: u8 } }", some("E", "A.x")),
            ("TypeScript", "type T = { ‹a: 1 };", some("T", "a")),
            ("TypeScript", "enum E { ‹A, B = 2 }", some("E", "A")),
            ("TypeScript", "enum E { A, ‹B = 2 }", some("E", "B")),
            (
                "TypeScript",
                "class C { constructor(private ‹w: number) {} }",
                some("C", "w"),
            ),
            // An object type inside a field has no name to lead to.
            (
                "TypeScript",
                "type T = { a: { ‹b: 1 } };",
                ("b".into(), None),
            ),
            ("TypeScript", "class C { ‹go() {} }", ("go".into(), None)),
        ] {
            assert_eq!(owner(language, text), expected, "{text}");
        }
    }

    #[test]
    fn members_stop_at_each_field() {
        let names = |language, text: &str, column| {
            let source = Source::parse(Language(language), text).unwrap();
            let found = source.declaration(0, column).unwrap();
            assert_eq!(found.kind, Kind::Type);
            let names: Vec<_> = found.members.into_iter().map(|m| m.name).collect();
            names.join(" ")
        };
        let text = "type T = Base & ({ a: { deep: 1 }; b?: () => { c: 1 } } | { d: 1 });";
        assert_eq!(names("TypeScript", text, 5), "a b d");
        let text = "class C { size = 1; constructor(private w: number, z: 1) {} go() { x = 1 } }";
        assert_eq!(names("TypeScript", text, 6), "size w");
        let text = "enum E { Move { by: i32 }, Stop, Say(String) }";
        assert_eq!(names("Rust", text, 5), "Move Move.by Stop Say");
        assert_eq!(names("Rust", "struct S { a: Vec<u8>, b: u8 }", 7), "a b");
    }
}
