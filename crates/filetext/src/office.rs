//! Parts of Office files (Office Open XML) that search inside files and the preview both read.

use std::collections::HashMap;

use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

/// `&amp;`, `&#x41;` and the like, which quick-xml reports apart from the text around them.
pub fn entity(g: &BytesRef<'_>) -> Option<String> {
    if let Ok(Some(c)) = g.resolve_char_ref() {
        return Some(c.to_string());
    }
    quick_xml::escape::resolve_predefined_entity(g.as_ref()).map(|s| s.to_string())
}

/// A deck's slides in the order they are shown, by their parts' names: from the slide list of
/// `ppt/presentation.xml` and the links it names them by (`ppt/_rels/presentation.xml.rels`),
/// or without a usable list slide1.xml, slide2.xml and so on of the zip's `names`.
pub fn slides<N: AsRef<str>>(
    presentation: &[u8],
    links: &[u8],
    names: impl Iterator<Item = N>,
) -> Vec<String> {
    let mut targets = HashMap::new();
    each_element(links, |e| {
        if e.local_name().as_ref() != "Relationship" {
            return;
        }
        let of = |name| attribute(e, |key| key == name);
        if let (Some(id), Some(target)) = (of("Id"), of("Target")) {
            let target = target.trim_start_matches('/');
            let target = target.strip_prefix("ppt/").unwrap_or(target);
            targets.insert(id, format!("ppt/{target}"));
        }
    });
    let mut order = Vec::new();
    each_element(presentation, |e| {
        if e.local_name().as_ref() == "sldId" {
            // `r:id`: its plain `id` is a number, not the link.
            let link = attribute(e, |key| key.ends_with(":id"));
            order.extend(link.and_then(|id| targets.get(&id).cloned()));
        }
    });
    if order.is_empty() {
        let mut found: Vec<(u32, String)> = names
            .filter_map(|n| {
                let n = n.as_ref();
                let number = n.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?;
                Some((number.parse().ok()?, n.to_string()))
            })
            .collect();
        found.sort();
        order = found.into_iter().map(|(_, n)| n).collect();
    }
    order
}

/// Each element of `xml` as it starts, up to the first error.
fn each_element(xml: &[u8], mut f: impl FnMut(&BytesStart<'_>)) {
    let mut r = Reader::from_reader(xml);
    loop {
        match r.read_event() {
            Ok(Event::Start(e) | Event::Empty(e)) => f(&e),
            Ok(Event::Eof) | Err(_) => return,
            _ => {}
        }
    }
}

fn attribute(e: &BytesStart<'_>, named: impl Fn(&str) -> bool) -> Option<String> {
    let mut all = e.attributes().flatten();
    let a = all.find(|a| named(a.key.as_ref()))?;
    let value = a.normalized_value(XmlVersion::Implicit1_0).ok()?;
    Some(value.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slides_come_in_the_decks_own_order_or_by_number() {
        let deck = br#"<p:presentation><p:sldIdLst><p:sldId id="256" r:id="rId3"/><p:sldId id="257" r:id="rId2"/><p:sldId id="258" r:id="gone"/></p:sldIdLst></p:presentation>"#;
        let links = br#"<Relationships><Relationship Id="rId2" Target="slides/slide1.xml"/><Relationship Id="rId3" Target="/ppt/slides/slide2.xml"/></Relationships>"#;
        let names = [
            "ppt/slides/slide10.xml",
            "ppt/slides/slide2.xml",
            "ppt/slides/slide1.xml",
            "ppt/slides/_rels/slide1.xml.rels",
        ];
        let slide = |n| format!("ppt/slides/slide{n}.xml");
        assert_eq!(slides(deck, links, names.iter()), [slide(2), slide(1)]);
        assert_eq!(
            slides(b"", b"", names.iter()),
            [slide(1), slide(2), slide(10)]
        );
    }
}
