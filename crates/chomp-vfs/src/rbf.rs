//! RBF0: binary XML. Converted back to XML text for reading.
//!
//! After "RBF0", an optional `fb ff 01 00` marks the wide form (8-byte
//! integers and floats; 4 bytes without it). Then u16 tokens:
//! - `ff ff` closes the open element;
//! - `fd ff`, u32 length, bytes (NUL-terminated): text content;
//! - anything else is a type (top 4 bits) and a name index (low 12 bits).
//!   An index one past the names seen so far brings the name inline
//!   (u16 length + bytes). Type 0 opens an element: u32 (unused here), u16
//!   attribute count, then the attributes, each a token like this one with
//!   its value. Other types are self-closing elements with a value:
//!   1 integer, 2 true, 3 false, 4 float, 5 three f32, 6 u16-length string.

use std::fmt::Write;

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub fn is_rbf(b: &[u8]) -> bool {
    b.starts_with(b"RBF0")
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
    wide: bool,
    names: Vec<String>,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], Error> {
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| Error(format!("unexpected end at {:#x}", self.at)))?;
        let s = &self.b[self.at..end];
        self.at = end;
        Ok(s)
    }
    fn u16(&mut self) -> Result<u16, Error> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Result<f32, Error> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn name(&mut self, idx: usize) -> Result<String, Error> {
        if idx == self.names.len() {
            let n = self.u16()? as usize;
            let s = String::from_utf8_lossy(self.take(n)?).into_owned();
            self.names.push(s);
        }
        self.names.get(idx).cloned().ok_or_else(|| Error(format!("unknown name {idx} at {:#x}", self.at)))
    }

    fn value(&mut self, ty: u16) -> Result<String, Error> {
        Ok(match ty {
            1 if self.wide => i64::from_le_bytes(self.take(8)?.try_into().unwrap()).to_string(),
            1 => i32::from_le_bytes(self.take(4)?.try_into().unwrap()).to_string(),
            2 => "true".into(),
            3 => "false".into(),
            4 if self.wide => f64::from_le_bytes(self.take(8)?.try_into().unwrap()).to_string(),
            4 => self.f32()?.to_string(),
            5 => {
                let (x, y, z) = (self.f32()?, self.f32()?, self.f32()?);
                format!("{x}, {y}, {z}")
            }
            6 => {
                let n = self.u16()? as usize;
                String::from_utf8_lossy(self.take(n)?).into_owned()
            }
            _ => return Err(Error(format!("value type {ty} at {:#x}", self.at))),
        })
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The document as indented XML.
pub fn to_xml(b: &[u8]) -> Result<String, Error> {
    if !is_rbf(b) {
        return Err(Error("not RBF0".into()));
    }
    let mut r = Reader { b, at: 4, wide: false, names: Vec::new() };
    if b.get(4..6) == Some(&[0xfb, 0xff]) {
        r.wide = true;
        r.at = 8;
    }
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    // Open elements, and whether each has had a child line yet.
    let mut stack: Vec<(String, bool)> = Vec::new();
    let indent = |n: usize| "  ".repeat(n);
    while r.at < b.len() {
        let t = r.u16()?;
        match t {
            0xffff => {
                let (name, children) = stack.pop().ok_or_else(|| Error(format!("closing tag without an element at {:#x}", r.at)))?;
                if children {
                    let _ = writeln!(out, "{}</{name}>", indent(stack.len()));
                } else {
                    out.push_str(&format!("</{name}>\n"));
                }
            }
            0xfffd => {
                let n = r.u32()? as usize;
                let s = String::from_utf8_lossy(r.take(n)?).trim_end_matches('\0').to_string();
                // Text sits inline: <Name>text</Name>.
                out.push_str(&escape(&s));
            }
            _ => {
                let (ty, idx) = (t >> 12, (t & 0xfff) as usize);
                let name = r.name(idx)?;
                if let Some(top) = stack.last_mut() {
                    if !top.1 {
                        top.1 = true;
                        out.push('\n');
                    }
                }
                if ty == 0 {
                    r.u32()?;
                    let count = r.u16()?;
                    let _ = write!(out, "{}<{name}", indent(stack.len()));
                    for _ in 0..count {
                        let a = r.u16()?;
                        let an = r.name((a & 0xfff) as usize)?;
                        let v = r.value(a >> 12)?;
                        let _ = write!(out, " {an}=\"{}\"", escape(&v));
                    }
                    out.push('>');
                    stack.push((name, false));
                } else {
                    let v = r.value(ty)?;
                    let _ = writeln!(out, "{}<{name} value=\"{}\" />", indent(stack.len()), escape(&v));
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(Error(format!("{} elements not closed", stack.len())));
    }
    Ok(out)
}

/// An element of a document read as a tree.
#[derive(Debug, Default)]
pub struct Node {
    pub name: String,
    /// Attributes and, for a leaf, its value under `value`, as [`to_xml`] writes them.
    pub attributes: Vec<(String, String)>,
    /// The element's inline payload, as stored (text, or a packed array).
    pub data: Vec<u8>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes.iter().find(|a| a.0 == name).map(|a| a.1.as_str())
    }

    /// The inline payload as text.
    pub fn text(&self) -> std::borrow::Cow<'_, str> {
        let end = self.data.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        String::from_utf8_lossy(&self.data[..end])
    }
}

/// The document's root element, with everything under it.
pub fn tree(b: &[u8]) -> Result<Node, Error> {
    if !is_rbf(b) {
        return Err(Error("not RBF0".into()));
    }
    let mut r = Reader { b, at: 4, wide: false, names: Vec::new() };
    if b.get(4..6) == Some(&[0xfb, 0xff]) {
        r.wide = true;
        r.at = 8;
    }
    let mut top = Node::default();
    let mut stack: Vec<Node> = Vec::new();
    while r.at < b.len() {
        let t = r.u16()?;
        match t {
            0xffff => {
                let node = stack.pop().ok_or_else(|| Error(format!("closing tag without an element at {:#x}", r.at)))?;
                stack.last_mut().unwrap_or(&mut top).children.push(node);
            }
            0xfffd => {
                let n = r.u32()? as usize;
                let data = r.take(n)?;
                if let Some(open) = stack.last_mut() {
                    open.data.extend_from_slice(data);
                }
            }
            _ => {
                let (ty, idx) = (t >> 12, (t & 0xfff) as usize);
                let mut node = Node { name: r.name(idx)?, ..Node::default() };
                if ty == 0 {
                    r.u32()?;
                    for _ in 0..r.u16()? {
                        let a = r.u16()?;
                        let name = r.name((a & 0xfff) as usize)?;
                        let value = r.value(a >> 12)?;
                        node.attributes.push((name, value));
                    }
                    stack.push(node);
                } else {
                    node.attributes.push(("value".into(), r.value(ty)?));
                    stack.last_mut().unwrap_or(&mut top).children.push(node);
                }
            }
        }
    }
    if !stack.is_empty() {
        return Err(Error(format!("{} elements not closed", stack.len())));
    }
    top.children.into_iter().next().ok_or_else(|| Error("empty document".into()))
}

#[cfg(test)]
mod tests {
    fn name(out: &mut Vec<u8>, token: u16, s: &str) {
        out.extend(token.to_le_bytes());
        out.extend((s.len() as u16).to_le_bytes());
        out.extend(s.as_bytes());
    }

    #[test]
    fn converts() {
        let mut b = b"RBF0".to_vec();
        b.extend([0xfb, 0xff, 1, 0]);
        name(&mut b, 0, "Root"); // element 0
        b.extend([0, 0, 0, 0, 1, 0]); // one attribute
        name(&mut b, 0x6001, "type"); // string attribute
        b.extend(3u16.to_le_bytes());
        b.extend(b"a<b");
        name(&mut b, 2, "Label");
        b.extend([0, 0, 0, 0, 0, 0]);
        b.extend([0xfd, 0xff, 3, 0, 0, 0]);
        b.extend(b"hi\0");
        b.extend([0xff, 0xff]);
        name(&mut b, 0x1003, "Count");
        b.extend(7i64.to_le_bytes());
        name(&mut b, 0x3004, "On");
        b.extend([0xff, 0xff]);
        let x = super::to_xml(&b).unwrap();
        assert_eq!(
            x,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Root type=\"a&lt;b\">\n  <Label>hi</Label>\n  <Count value=\"7\" />\n  <On value=\"false\" />\n</Root>\n"
        );
    }
}
