//! Small namespace-aware XML tree parser built on quick-xml events.
//!
//! It accepts a bounded UTF-8 document, forbids DTDs, resolves only the five
//! predefined XML entities plus character references, and bounds tree shape.

use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;
use quick_xml::XmlVersion;

pub(crate) const MAX_XML_DEPTH: usize = 64;
pub(crate) const MAX_XML_ELEMENTS: usize = 100_000;

/// An element with its resolved namespace URI and direct character data.
#[derive(Clone)]
pub(crate) struct Element {
    pub(crate) ns: String,
    pub(crate) local: String,
    pub(crate) text: String,
    pub(crate) children: Vec<Element>,
}

impl Element {
    pub(crate) fn is(&self, ns: &str, local: &str) -> bool {
        self.ns == ns && self.local == local
    }

    pub(crate) fn child(&self, ns: &str, local: &str) -> Option<&Element> {
        self.children.iter().find(|child| child.is(ns, local))
    }

    pub(crate) fn children<'a>(&'a self, ns: &'a str, local: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |child| child.is(ns, local))
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum XmlError {
    Malformed,
    DtdForbidden,
    TooComplex,
}

struct Builder {
    ns: String,
    local: String,
    qname: String,
    text: String,
    children: Vec<Element>,
}

/// Parse one complete XML document. Anything other than a single root is rejected.
pub(crate) fn parse_document(bytes: &[u8]) -> Result<Element, XmlError> {
    let source = std::str::from_utf8(bytes).map_err(|_| XmlError::Malformed)?;
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut reader = NsReader::from_str(source);
    let mut stack: Vec<Builder> = Vec::new();
    let mut root: Option<Element> = None;
    let mut element_count = 0usize;

    loop {
        let (ns_result, event) = reader
            .read_resolved_event()
            .map_err(|_| XmlError::Malformed)?;
        let ns = match ns_result {
            ResolveResult::Bound(namespace) => namespace.as_ref().to_owned(),
            ResolveResult::Unbound => String::new(),
            ResolveResult::Unknown(_) => return Err(XmlError::Malformed),
        };

        match event {
            Event::Start(tag) => {
                if stack.is_empty() && root.is_some() {
                    return Err(XmlError::Malformed);
                }
                element_count += 1;
                if element_count > MAX_XML_ELEMENTS || stack.len() >= MAX_XML_DEPTH {
                    return Err(XmlError::TooComplex);
                }
                let qname = tag.name().as_ref().to_owned();
                let local = tag.name().local_name().as_ref().to_owned();
                stack.push(Builder {
                    ns,
                    local,
                    qname,
                    text: String::new(),
                    children: Vec::new(),
                });
            }
            Event::Empty(tag) => {
                element_count += 1;
                // A self-closing element is a real element nested one level
                // below the current stack, so it must hit the same depth limit
                // as a paired Start/End element.
                if element_count > MAX_XML_ELEMENTS || stack.len() >= MAX_XML_DEPTH {
                    return Err(XmlError::TooComplex);
                }
                let local = tag.name().local_name().as_ref().to_owned();
                let element = Element {
                    ns,
                    local,
                    text: String::new(),
                    children: Vec::new(),
                };
                attach(element, &mut stack, &mut root)?;
            }
            Event::End(tag) => {
                let Some(builder) = stack.pop() else {
                    return Err(XmlError::Malformed);
                };
                if tag.name().as_ref() != builder.qname {
                    return Err(XmlError::Malformed);
                }
                let element = Element {
                    ns: builder.ns,
                    local: builder.local,
                    text: builder.text,
                    children: builder.children,
                };
                attach(element, &mut stack, &mut root)?;
            }
            Event::Text(text) => {
                let content = text.xml_content(XmlVersion::Implicit1_0);
                append_text(&mut stack, &mut root, content.as_ref())?;
            }
            Event::CData(data) => {
                let content = data.xml_content(XmlVersion::Implicit1_0);
                append_text(&mut stack, &mut root, content.as_ref())?;
            }
            Event::GeneralRef(reference) => {
                let resolved = if let Some(character) = reference
                    .resolve_char_ref()
                    .map_err(|_| XmlError::Malformed)?
                {
                    let mut bytes = [0u8; 4];
                    character.encode_utf8(&mut bytes).to_owned()
                } else if let Some(entity) = quick_xml::escape::resolve_predefined_entity(&reference) {
                    entity.to_owned()
                } else {
                    // No DTD is accepted, so no other entity can be declared.
                    return Err(XmlError::Malformed);
                };
                append_text(&mut stack, &mut root, &resolved)?;
            }
            Event::DocType(_) => return Err(XmlError::DtdForbidden),
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) => {}
            Event::Eof => break,
        }
    }

    if !stack.is_empty() {
        return Err(XmlError::Malformed);
    }
    root.ok_or(XmlError::Malformed)
}

fn attach(
    element: Element,
    stack: &mut [Builder],
    root: &mut Option<Element>,
) -> Result<(), XmlError> {
    if let Some(parent) = stack.last_mut() {
        parent.children.push(element);
    } else if root.is_some() {
        return Err(XmlError::Malformed);
    } else {
        *root = Some(element);
    }
    Ok(())
}

fn append_text(
    stack: &mut [Builder],
    root: &mut Option<Element>,
    text: &str,
) -> Result<(), XmlError> {
    if let Some(parent) = stack.last_mut() {
        parent.text.push_str(text);
    } else if root.is_none() && !text.trim().is_empty() {
        return Err(XmlError::Malformed);
    }
    Ok(())
}
