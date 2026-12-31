//! Just enough XML to read the settings files of Lightroom and Camera Raw. Nothing is copied, because
//! some attributes hold hundreds of kilobytes.

use std::borrow::Cow;

const MAX_DEPTH: usize = 64;

#[derive(Debug, Default)]
pub struct Node<'a> {
    pub name: &'a str,
    /// As written in the file, see [`unescape`].
    attributes: Vec<(&'a str, &'a str)>,
    pub children: Vec<Node<'a>>,
    text: &'a str,
}

impl<'a> Node<'a> {
    /// The outermost node has no name and contains everything else. Reads as far as it can.
    pub fn parse(mut rest: &'a str) -> Self {
        let mut open = vec![Self::default()];
        while let Some(start) = rest.find('<') {
            if let Some(node) = open.last_mut()
                && node.text.is_empty()
            {
                node.text = rest[..start].trim();
            }
            rest = &rest[start..];
            let skip_to = |end: &str| rest.find(end).map_or("", |at| &rest[at + end.len()..]);
            if rest.starts_with("<!--") {
                rest = skip_to("-->");
            } else if rest.starts_with("<?") || rest.starts_with("<!") {
                rest = skip_to(">");
            } else if rest.starts_with("</") {
                rest = skip_to(">");
                if open.len() > 1 {
                    close(&mut open);
                }
            } else {
                let Some((node, complete, after)) = tag(&rest[1..]) else {
                    break;
                };
                rest = after;
                open.push(node);
                if complete || open.len() > MAX_DEPTH {
                    close(&mut open);
                }
            }
        }
        while open.len() > 1 {
            close(&mut open);
        }
        open.pop().unwrap_or_default()
    }

    pub fn attribute(&self, name: &str) -> Option<&'a str> {
        let mut all = self.attributes.iter();
        all.find(|(key, _)| *key == name).map(|(_, value)| *value)
    }

    pub fn child(&self, name: &str) -> Option<&Self> {
        self.children.iter().find(|node| node.name == name)
    }

    /// Finds nodes at any depth, from the outside in.
    pub fn find(&self, name: &str) -> Option<&Self> {
        self.child(name)
            .or_else(|| self.children.iter().find_map(|node| node.find(name)))
    }

    pub fn text(&self) -> Cow<'a, str> {
        unescape(self.text)
    }
}

fn close<'a>(open: &mut Vec<Node<'a>>) {
    if let Some(node) = open.pop()
        && let Some(parent) = open.last_mut()
    {
        parent.children.push(node);
    }
}

/// What follows a `<`: the node, whether it ends right there, and the rest of the file.
fn tag(from: &str) -> Option<(Node<'_>, bool, &str)> {
    let end = from.find(|c: char| c.is_whitespace() || c == '>' || c == '/')?;
    let mut node = Node {
        name: &from[..end],
        ..Default::default()
    };
    let mut rest = from[end..].trim_start();
    loop {
        if let Some(after) = rest.strip_prefix('>') {
            return Some((node, false, after));
        }
        if let Some(after) = rest.strip_prefix("/>") {
            return Some((node, true, after));
        }
        let (name, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, after) = after[1..].split_once(quote)?;
        node.attributes.push((name.trim(), value));
        rest = after.trim_start();
    }
}

pub fn unescape(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let known = rest.split_once(';').and_then(|(name, after)| {
            let c = match &name[1..] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                other => {
                    let number = other.strip_prefix('#')?;
                    let code = match number.strip_prefix('x') {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => number.parse(),
                    };
                    char::from_u32(code.ok()?)?
                }
            };
            Some((c, after))
        });
        match known {
            Some((c, after)) => {
                out.push(c);
                rest = after;
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_attributes_children_and_text() {
        let text = r#"<?xml version="1.0"?><!-- <no> --><a one="1" two='a "b" &amp; c'>
            <b/><list><li>0, 0</li><li>255,&#32;255</li></list></a>"#;
        let root = Node::parse(text);
        let a = root.child("a").unwrap();
        assert_eq!(a.attribute("one"), Some("1"));
        assert_eq!(unescape(a.attribute("two").unwrap()), "a \"b\" & c");
        let list: Vec<_> = root.find("list").unwrap().children.iter().collect();
        assert_eq!(list[1].text(), "255, 255");
        assert!(a.child("li").is_none() && a.child("b").is_some());
    }

    #[test]
    fn damaged_files_are_read_as_far_as_possible() {
        for text in ["", "<", "<a", "<a b", "<a b=\"", "</a></a>", "<a><b>", "&;&#x;&#99999999;"] {
            Node::parse(text);
            unescape(text);
        }
        assert!(Node::parse("<a><b>").find("b").is_some());
        let deep = "<a>".repeat(100_000);
        Node::parse(&deep);
    }
}
