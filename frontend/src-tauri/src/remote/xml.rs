//! The little XML that WebDAV and S3 answers need: a tree of names (without prefix), texts and children.

use super::{RemoteError, Result};
use quick_xml::events::Event;

#[derive(Debug, Default)]
pub struct Node {
    pub name: String,
    pub text: String,
    pub children: Vec<Node>,
}

impl Node {
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.children.iter().filter(move |n| n.name == name)
    }
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|n| n.name == name)
    }
    pub fn text_of(&self, name: &str) -> Option<&str> {
        self.child(name).map(|n| n.text.trim()).filter(|t| !t.is_empty())
    }
}

/// The root element. Unknown entities and a document that ends too early are errors: half a listing is never a listing.
pub fn parse(text: &str) -> Result<Node> {
    let bad = |why: String| RemoteError::Refused(format!("The server's answer could not be read: {why}"));
    let mut reader = quick_xml::Reader::from_str(text);
    let mut stack = vec![Node::default()];
    loop {
        let event = reader.read_event().map_err(|err| bad(err.to_string()))?;
        let name = |raw: &[u8]| String::from_utf8_lossy(raw).into_owned();
        match event {
            Event::Start(tag) => {
                if stack.len() > 32 {
                    return Err(bad("too many levels".into()));
                }
                stack.push(Node { name: name(tag.local_name().as_ref()), ..Node::default() });
            }
            Event::Empty(tag) => {
                let node = Node { name: name(tag.local_name().as_ref()), ..Node::default() };
                stack.last_mut().expect("root").children.push(node);
            }
            Event::End(_) => {
                let done = stack.pop().expect("the reader checks that tags match");
                stack.last_mut().ok_or_else(|| bad("too many end tags".into()))?.children.push(done);
            }
            Event::Text(part) => stack.last_mut().expect("root").text.push_str(&part.decode().map_err(|err| bad(err.to_string()))?),
            Event::CData(part) => stack.last_mut().expect("root").text.push_str(&String::from_utf8_lossy(&part)),
            Event::GeneralRef(entity) => {
                let entity = entity.decode().map_err(|err| bad(err.to_string()))?;
                let letter = quick_xml::escape::unescape(&format!("&{entity};")).map_err(|err| bad(err.to_string()))?.into_owned();
                stack.last_mut().expect("root").text.push_str(&letter);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    match (stack.len(), stack.pop().and_then(|mut root| root.children.pop())) {
        (1, Some(root)) => Ok(root),
        _ => Err(bad("it is not complete".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_texts_and_entities_come_through() {
        let root = parse("<?xml version=\"1.0\"?><D:a xmlns:D=\"DAV:\"><D:b>x &amp; &#228;&lt;</D:b><c/><D:b><![CDATA[1<2]]></D:b></D:a>").unwrap();
        assert_eq!(root.name, "a");
        assert_eq!(root.all("b").map(|n| n.text.as_str()).collect::<Vec<_>>(), ["x & ä<", "1<2"]);
        assert!(root.child("c").is_some() && root.text_of("c").is_none());
    }

    #[test]
    fn half_an_answer_is_an_error() {
        for bad in ["", "<a><b>1</b>", "<a>&unknown;</a>", "not xml", "<a></b>"] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
        assert!(parse(&format!("{}{}", "<a>".repeat(100), "</a>".repeat(100))).is_err());
    }
}
