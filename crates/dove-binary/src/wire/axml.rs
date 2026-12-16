//! Android's binary XML (AXML), the compiled form of an APK's
//! `AndroidManifest.xml` (and of its XML resources). The engine stores the
//! manifest as a member and checks it is there, but does not decode it, so
//! this reads it: the string pool (UTF-16 or UTF-8), the resource map that
//! names stripped attributes, namespaces, start and end elements, and each
//! attribute's typed value.
//!
//! The file comes from the package, so nothing in it is trusted: every
//! offset and count is checked against the chunk it belongs to and the
//! reader stops at the first malformed chunk with the reason.

use std::fmt;

/// The most strings a pool may declare: far above any manifest, low enough
/// that a hostile count cannot make the reader allocate gigabytes.
const MAX_STRINGS: usize = 1 << 20;
/// The most elements read (a manifest has hundreds at most).
const MAX_ELEMENTS: usize = 1 << 18;
/// The deepest nesting read.
const MAX_DEPTH: usize = 256;

const RES_XML_TYPE: u16 = 0x0003;
const RES_STRING_POOL_TYPE: u16 = 0x0001;
const RES_XML_RESOURCE_MAP_TYPE: u16 = 0x0180;
const RES_XML_START_NAMESPACE_TYPE: u16 = 0x0100;
const RES_XML_END_NAMESPACE_TYPE: u16 = 0x0101;
const RES_XML_START_ELEMENT_TYPE: u16 = 0x0102;
const RES_XML_END_ELEMENT_TYPE: u16 = 0x0103;
const RES_XML_CDATA_TYPE: u16 = 0x0104;
const UTF8_FLAG: u32 = 0x100;
const NO_INDEX: u32 = u32::MAX;

/// The Android namespace the manifest's attributes live in.
pub const ANDROID_NS: &str = "http://schemas.android.com/apk/res/android";

/// Why a file is not readable binary XML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxmlError(pub String);

impl fmt::Display for AxmlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AxmlError {}

fn bad(reason: impl Into<String>) -> AxmlError {
    AxmlError(reason.into())
}

/// An attribute's typed value (`Res_value`).
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    String(String),
    /// `@0x7f0a0001`: a resource.
    Reference(u32),
    /// `?0x7f010001`: a theme attribute.
    Attribute(u32),
    Boolean(bool),
    Int(i32),
    Hex(u32),
    Float(f32),
    /// A dimension: the value and its unit (`dp`, `sp`, `px`…).
    Dimension(f32, &'static str),
    /// A fraction: the value and whether it is of the parent (`%p`).
    Fraction(f32, bool),
    /// `#AARRGGBB` and its shorter forms, as written.
    Color(u32, u8),
    Null,
    /// A type this reader does not know: its code and raw data.
    Other(u8, u32),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::String(text) => f.write_str(text),
            Value::Reference(id) => write!(f, "@0x{id:08x}"),
            Value::Attribute(id) => write!(f, "?0x{id:08x}"),
            Value::Boolean(on) => write!(f, "{on}"),
            Value::Int(n) => write!(f, "{n}"),
            Value::Hex(n) => write!(f, "0x{n:x}"),
            Value::Float(n) => write!(f, "{n}"),
            Value::Dimension(n, unit) => write!(f, "{n}{unit}"),
            Value::Fraction(n, parent) => write!(f, "{}%{}", n * 100.0, if *parent { "p" } else { "" }),
            Value::Color(argb, 0x1c) => write!(f, "#{argb:08x}"),
            Value::Color(argb, 0x1d) => write!(f, "#{:06x}", argb & 0xff_ffff),
            Value::Color(argb, 0x1e) => {
                write!(f, "#{:x}{:x}{:x}{:x}", argb >> 28, (argb >> 20) & 0xf, (argb >> 12) & 0xf, (argb >> 4) & 0xf)
            }
            Value::Color(argb, _) => write!(f, "#{:x}{:x}{:x}", (argb >> 20) & 0xf, (argb >> 12) & 0xf, (argb >> 4) & 0xf),
            Value::Null => f.write_str("@null"),
            Value::Other(kind, data) => write!(f, "(type 0x{kind:02x})0x{data:x}"),
        }
    }
}

/// One attribute of an element.
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    /// The namespace's URI, when it has one.
    pub namespace: Option<String>,
    /// Its prefix in the file (`android`), when the namespace declared one.
    pub prefix: Option<String>,
    pub name: String,
    /// The framework or app resource ID naming it (the resource map).
    pub resource_id: Option<u32>,
    pub value: Value,
}

impl Attribute {
    /// `android:name`, or the bare name.
    pub fn qualified_name(&self) -> String {
        match &self.prefix {
            Some(prefix) => format!("{prefix}:{}", self.name),
            None => self.name.clone(),
        }
    }

    fn is_android(&self) -> bool {
        self.namespace.as_deref() == Some(ANDROID_NS)
    }
}

/// One element, in document order.
#[derive(Debug, Clone, PartialEq)]
pub struct Element {
    /// 0 for the root.
    pub depth: usize,
    pub name: String,
    pub attributes: Vec<Attribute>,
    /// Its line in the source XML the file was compiled from.
    pub line: u32,
    /// Text inside it (rare in a manifest).
    pub text: Option<String>,
    /// How many elements follow it that are inside it.
    pub descendants: usize,
}

impl Element {
    /// The value of the `android:` attribute `name`.
    pub fn android(&self, name: &str) -> Option<&Value> {
        self.attributes.iter().find(|attribute| attribute.is_android() && attribute.name == name).map(|attribute| &attribute.value)
    }

    /// The value of the attribute `name` without a namespace.
    pub fn plain(&self, name: &str) -> Option<&Value> {
        self.attributes.iter().find(|attribute| attribute.namespace.is_none() && attribute.name == name).map(|attribute| &attribute.value)
    }

    /// The start tag, as XML: `<receiver android:name="…" android:exported="true">`.
    pub fn start_tag(&self, namespaces: &[(String, String)], closed: bool) -> String {
        let mut out = format!("<{}", self.name);
        for (prefix, uri) in namespaces {
            out.push_str(&format!(" xmlns:{prefix}=\"{}\"", escape_attribute(uri)));
        }
        for attribute in &self.attributes {
            out.push_str(&format!(" {}=\"{}\"", attribute.qualified_name(), escape_attribute(&attribute.value.to_string())));
        }
        out.push_str(if closed { "/>" } else { ">" });
        out
    }
}

fn escape_attribute(text: &str) -> String {
    text.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;")
}

/// A decoded binary XML document.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    /// Every element, in document order (a pre-order walk of the tree).
    pub elements: Vec<Element>,
    /// The namespaces the root declared: (prefix, URI).
    pub namespaces: Vec<(String, String)>,
}

/// One line of the document shown as XML text.
#[derive(Debug, Clone, PartialEq)]
pub struct XmlLine {
    pub depth: usize,
    pub text: String,
    /// The element the line opens or closes.
    pub element: usize,
}

impl Document {
    pub fn root(&self) -> Option<&Element> {
        self.elements.first()
    }

    /// The elements directly inside element `parent`.
    pub fn children(&self, parent: usize) -> impl Iterator<Item = usize> + '_ {
        let depth = self.elements.get(parent).map_or(0, |element| element.depth + 1);
        let end = self.elements.get(parent).map_or(parent, |element| parent + 1 + element.descendants);
        (parent + 1..end.min(self.elements.len())).filter(move |&ix| self.elements[ix].depth == depth)
    }

    /// The document as indented XML, one line per tag (and text).
    pub fn xml_lines(&self) -> Vec<XmlLine> {
        let mut lines = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        for (ix, element) in self.elements.iter().enumerate() {
            while let Some(&top) = open.last() {
                if self.elements[top].depth < element.depth {
                    break;
                }
                open.pop();
                lines.push(XmlLine { depth: self.elements[top].depth, text: format!("</{}>", self.elements[top].name), element: top });
            }
            let namespaces: &[(String, String)] = if ix == 0 { &self.namespaces } else { &[] };
            let leaf = element.descendants == 0 && element.text.is_none();
            lines.push(XmlLine { depth: element.depth, text: element.start_tag(namespaces, leaf), element: ix });
            if let Some(text) = element.text.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
                lines.push(XmlLine { depth: element.depth + 1, text: text.replace('&', "&amp;").replace('<', "&lt;"), element: ix });
            }
            if !leaf {
                open.push(ix);
            }
        }
        while let Some(top) = open.pop() {
            lines.push(XmlLine { depth: self.elements[top].depth, text: format!("</{}>", self.elements[top].name), element: top });
        }
        lines
    }
}

/// Little-endian reads that fail instead of panicking.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn u8(&self, at: usize) -> Result<u8, AxmlError> {
        self.0.get(at).copied().ok_or_else(|| bad(format!("the file ends at byte {at}")))
    }

    fn u16(&self, at: usize) -> Result<u16, AxmlError> {
        let bytes = self
            .0
            .get(at..at.checked_add(2).ok_or_else(|| bad("an offset overflows"))?)
            .ok_or_else(|| bad(format!("the file ends at byte {at}")))?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&self, at: usize) -> Result<u32, AxmlError> {
        let bytes = self
            .0
            .get(at..at.checked_add(4).ok_or_else(|| bad("an offset overflows"))?)
            .ok_or_else(|| bad(format!("the file ends at byte {at}")))?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

/// The string pool: unique offsets decoded once and shared via `Rc<str>`.
struct Pool {
    strings: Vec<std::rc::Rc<str>>,
}

impl Pool {
    fn parse(chunk: &Bytes<'_>) -> Result<Pool, AxmlError> {
        let size = chunk.0.len();
        if size < 28 {
            return Err(bad("the string pool header is truncated"));
        }
        let header = chunk.u16(2)? as usize;
        let count = chunk.u32(8)? as usize;
        let flags = chunk.u32(16)?;
        let strings_start = chunk.u32(20)? as usize;
        if count > MAX_STRINGS {
            return Err(bad(format!("the string pool declares {count} strings")));
        }
        let offsets_bytes = count.checked_mul(4).ok_or_else(|| bad("the string pool's offsets overflow"))?;
        let offsets_end = header.checked_add(offsets_bytes).ok_or_else(|| bad("the string pool's offsets overflow"))?;
        if header < 28 || offsets_end > size || strings_start > size {
            return Err(bad("the string pool's offsets run past it"));
        }
        let utf8 = flags & UTF8_FLAG != 0;
        let max_decoded = size.saturating_mul(4).max(64 * 1024);
        let mut decoded_bytes = 0usize;
        let mut by_offset: std::collections::HashMap<usize, std::rc::Rc<str>> = std::collections::HashMap::new();
        let mut strings = Vec::with_capacity(count);
        for ix in 0..count {
            let rel = chunk.u32(header + ix * 4)? as usize;
            let at = strings_start.checked_add(rel).ok_or_else(|| bad(format!("string {ix} offset overflows")))?;
            if at >= size {
                return Err(bad(format!("string {ix} starts past the pool")));
            }
            if let Some(shared) = by_offset.get(&at) {
                strings.push(std::rc::Rc::clone(shared));
                continue;
            }
            let text = if utf8 { utf8_string(chunk, at, size)? } else { utf16_string(chunk, at, size)? };
            decoded_bytes = decoded_bytes.saturating_add(text.len());
            if decoded_bytes > max_decoded {
                return Err(bad("the string pool exceeds its decoded size budget"));
            }
            let shared: std::rc::Rc<str> = std::rc::Rc::from(text);
            by_offset.insert(at, std::rc::Rc::clone(&shared));
            strings.push(shared);
        }
        Ok(Pool { strings })
    }

    fn get(&self, index: u32) -> Result<Option<&str>, AxmlError> {
        if index == NO_INDEX {
            return Ok(None);
        }
        self.strings.get(index as usize).map(|text| Some(text.as_ref())).ok_or_else(|| bad(format!("string {index} is not in the pool")))
    }
}

fn utf8_string(data: &Bytes<'_>, mut at: usize, end: usize) -> Result<String, AxmlError> {
    // The length in UTF-16 units, then in bytes, each one or two bytes.
    let length = |at: &mut usize| -> Result<usize, AxmlError> {
        let first = data.u8(*at)? as usize;
        *at = at.checked_add(1).ok_or_else(|| bad("a string offset overflows"))?;
        if first & 0x80 == 0 {
            return Ok(first);
        }
        let second = data.u8(*at)? as usize;
        *at = at.checked_add(1).ok_or_else(|| bad("a string offset overflows"))?;
        Ok(((first & 0x7f) << 8) | second)
    };
    let _units = length(&mut at)?;
    let bytes = length(&mut at)?;
    let stop = at.checked_add(bytes).filter(|stop| *stop <= end).ok_or_else(|| bad("a string runs past the pool"))?;
    let text = data.0.get(at..stop).ok_or_else(|| bad("a string runs past the pool"))?;
    Ok(String::from_utf8_lossy(text).into_owned())
}

fn utf16_string(data: &Bytes<'_>, mut at: usize, end: usize) -> Result<String, AxmlError> {
    let first = data.u16(at)? as usize;
    at = at.checked_add(2).ok_or_else(|| bad("a string offset overflows"))?;
    let units = if first & 0x8000 == 0 {
        first
    } else {
        let second = data.u16(at)? as usize;
        at = at.checked_add(2).ok_or_else(|| bad("a string offset overflows"))?;
        ((first & 0x7fff) << 16) | second
    };
    let byte_len = units.checked_mul(2).ok_or_else(|| bad("a string runs past the pool"))?;
    let stop = at.checked_add(byte_len).filter(|stop| *stop <= end).ok_or_else(|| bad("a string runs past the pool"))?;
    let _ = stop;
    let code: Vec<u16> = (0..units).map(|ix| data.u16(at + ix * 2)).collect::<Result<_, _>>()?;
    Ok(String::from_utf16_lossy(&code))
}

fn value(data: &Bytes<'_>, at: usize, raw: u32, pool: &Pool) -> Result<Value, AxmlError> {
    let kind = data.u8(at + 3)?;
    let word = data.u32(at + 4)?;
    let complex = |word: u32| -> f32 {
        // Mantissa in the top 24 bits, radix in bits 4-5.
        let mantissa = (word & 0xffff_ff00) as i32 as f32;
        let shift = [8u32, 15, 23, 31][((word >> 4) & 3) as usize];
        mantissa / (1u64 << shift) as f32
    };
    Ok(match kind {
        0x00 => Value::Null,
        0x01 | 0x07 => Value::Reference(word),
        0x02 | 0x08 => Value::Attribute(word),
        0x03 => Value::String(pool.get(word)?.or(pool.get(raw)?).unwrap_or_default().to_owned()),
        0x04 => Value::Float(f32::from_bits(word)),
        0x05 => {
            let unit = ["px", "dp", "sp", "pt", "in", "mm"].get((word & 0xf) as usize).copied().unwrap_or("");
            Value::Dimension(complex(word), unit)
        }
        0x06 => Value::Fraction(complex(word), word & 0xf == 1),
        0x10 => Value::Int(word as i32),
        0x11 => Value::Hex(word),
        0x12 => Value::Boolean(word != 0),
        0x1c..=0x1f => Value::Color(word, kind),
        other => Value::Other(other, word),
    })
}

/// The name of a framework attribute by its resource ID, for manifests
/// whose attribute names were stripped (the name string is empty and only
/// the resource map says which attribute it is). The manifest attributes
/// apps use, each checked against real manifests.
pub fn framework_attribute(id: u32) -> Option<&'static str> {
    Some(match id {
        0x0101_0000 => "theme",
        0x0101_0001 => "label",
        0x0101_0002 => "icon",
        0x0101_0003 => "name",
        0x0101_0006 => "permission",
        0x0101_000e => "enabled",
        0x0101_000f => "debuggable",
        0x0101_0010 => "exported",
        0x0101_0011 => "process",
        0x0101_0012 => "taskAffinity",
        0x0101_0017 => "excludeFromRecents",
        0x0101_0018 => "authorities",
        0x0101_001b => "grantUriPermissions",
        0x0101_001c => "priority",
        0x0101_001d => "launchMode",
        0x0101_001f => "configChanges",
        0x0101_0024 => "value",
        0x0101_0026 => "mimeType",
        0x0101_0027 => "scheme",
        0x0101_002a => "path",
        0x0101_020c => "minSdkVersion",
        0x0101_021b => "versionCode",
        0x0101_021c => "versionName",
        0x0101_026c => "anyDensity",
        0x0101_0270 => "targetSdkVersion",
        0x0101_0280 => "allowBackup",
        0x0101_0284 => "smallScreens",
        0x0101_0285 => "normalScreens",
        0x0101_0286 => "largeScreens",
        0x0101_028e => "required",
        0x0101_02b7 => "installLocation",
        0x0101_02be => "logo",
        0x0101_03c9 => "showOnLockScreen",
        0x0101_04ea => "extractNativeLibs",
        0x0101_0569 => "showWhenLocked",
        0x0101_0572 => "compileSdkVersion",
        0x0101_0573 => "compileSdkVersionCodename",
        0x0101_063e => "dataExtractionRules",
        _ => return None,
    })
}

/// Decode binary XML.
pub fn parse(bytes: &[u8]) -> Result<Document, AxmlError> {
    let data = Bytes(bytes);
    if data.u16(0)? != RES_XML_TYPE {
        return Err(bad("this is not binary XML"));
    }
    let header = data.u16(2)? as usize;
    let total = (data.u32(4)? as usize).min(bytes.len());
    let mut pool: Option<Pool> = None;
    let mut resource_ids: Vec<u32> = Vec::new();
    let mut document = Document::default();
    // (prefix, uri) declared and not yet closed.
    let mut scopes: Vec<(String, String)> = Vec::new();
    // Open elements: their index in `document.elements`.
    let mut open: Vec<usize> = Vec::new();
    let mut at = header.max(8);
    while at.checked_add(8).is_some_and(|next| next <= total) {
        let kind = data.u16(at)?;
        let chunk_header = data.u16(at + 2)? as usize;
        let size = data.u32(at + 4)? as usize;
        let end = at.checked_add(size).ok_or_else(|| bad(format!("a chunk at byte {at} overflows")))?;
        if size < 8 || end > total || chunk_header < 8 || chunk_header > size {
            return Err(bad(format!("a chunk at byte {at} has a bad size")));
        }
        let chunk = Bytes(&bytes[at..end]);
        match kind {
            RES_STRING_POOL_TYPE => pool = Some(Pool::parse(&chunk)?),
            RES_XML_RESOURCE_MAP_TYPE => {
                resource_ids = (0..(size - chunk_header) / 4).map(|ix| chunk.u32(chunk_header + ix * 4)).collect::<Result<_, _>>()?;
            }
            RES_XML_START_NAMESPACE_TYPE
            | RES_XML_END_NAMESPACE_TYPE
            | RES_XML_START_ELEMENT_TYPE
            | RES_XML_END_ELEMENT_TYPE
            | RES_XML_CDATA_TYPE => {
                let pool = pool.as_ref().ok_or_else(|| bad("an element comes before the string pool"))?;
                if chunk_header < 16 {
                    return Err(bad(format!("a chunk at byte {at} has a short header")));
                }
                let line = chunk.u32(8)?;
                let ext = chunk_header;
                match kind {
                    RES_XML_START_NAMESPACE_TYPE => {
                        let prefix = pool.get(chunk.u32(ext)?)?.unwrap_or_default().to_owned();
                        let uri = pool.get(chunk.u32(ext + 4)?)?.unwrap_or_default().to_owned();
                        if document.elements.is_empty() {
                            document.namespaces.push((prefix.clone(), uri.clone()));
                        }
                        scopes.push((prefix, uri));
                    }
                    RES_XML_END_NAMESPACE_TYPE => {
                        scopes.pop();
                    }
                    RES_XML_START_ELEMENT_TYPE => {
                        if document.elements.len() >= MAX_ELEMENTS || open.len() >= MAX_DEPTH {
                            return Err(bad("the document is too large"));
                        }
                        let name = pool.get(chunk.u32(ext + 4)?)?.unwrap_or_default().to_owned();
                        let start = chunk.u16(ext + 8)? as usize;
                        let stride = chunk.u16(ext + 10)? as usize;
                        let count = chunk.u16(ext + 12)? as usize;
                        let attrs_start =
                            ext.checked_add(start).ok_or_else(|| bad(format!("element <{name}> has attributes past its chunk")))?;
                        let attrs_len =
                            count.checked_mul(stride).ok_or_else(|| bad(format!("element <{name}> has attributes past its chunk")))?;
                        let attrs_end = attrs_start
                            .checked_add(attrs_len)
                            .ok_or_else(|| bad(format!("element <{name}> has attributes past its chunk")))?;
                        if stride < 20 || attrs_end > size {
                            return Err(bad(format!("element <{name}> has attributes past its chunk")));
                        }
                        let mut attributes = Vec::with_capacity(count);
                        for ix in 0..count {
                            let a = attrs_start + ix * stride;
                            let namespace = pool.get(chunk.u32(a)?)?.map(str::to_owned);
                            let name_index = chunk.u32(a + 4)?;
                            let resource_id = resource_ids.get(name_index as usize).copied();
                            let mut name = pool.get(name_index)?.unwrap_or_default().to_owned();
                            if name.is_empty() {
                                name = resource_id
                                    .and_then(framework_attribute)
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| resource_id.map(|id| format!("0x{id:08x}")).unwrap_or_default());
                            }
                            let prefix = namespace
                                .as_ref()
                                .and_then(|uri| scopes.iter().rev().find(|(_, scope)| scope == uri))
                                .map(|(prefix, _)| prefix.clone());
                            let raw = chunk.u32(a + 8)?;
                            attributes.push(Attribute { namespace, prefix, name, resource_id, value: value(&chunk, a + 12, raw, pool)? });
                        }
                        document.elements.push(Element { depth: open.len(), name, attributes, line, text: None, descendants: 0 });
                        open.push(document.elements.len() - 1);
                    }
                    RES_XML_END_ELEMENT_TYPE => {
                        let closed = open.pop().ok_or_else(|| bad("an end tag closes nothing"))?;
                        document.elements[closed].descendants = document.elements.len() - closed - 1;
                    }
                    _ => {
                        if let (Some(&parent), Some(text)) = (open.last(), pool.get(chunk.u32(ext)?)?) {
                            let element = &mut document.elements[parent];
                            element.text.get_or_insert_with(String::new).push_str(text);
                        }
                    }
                }
            }
            // Other chunks (e.g. a future kind) are skipped whole.
            _ => {}
        }
        at = end;
    }
    if document.elements.is_empty() {
        return Err(bad("the document has no elements"));
    }
    // A cut file: close what is open.
    while let Some(closed) = open.pop() {
        document.elements[closed].descendants = document.elements.len() - closed - 1;
    }
    Ok(document)
}

#[cfg(test)]
pub(crate) mod build {
    //! A small AXML writer for tests: what aapt2 writes, without styles.

    /// An attribute to write: (android namespace?, name, resource id, type, data or string).
    pub enum Data<'a> {
        Str(&'a str),
        Typed(u8, u32),
    }

    pub struct Attr<'a> {
        pub android: bool,
        pub name: &'a str,
        pub resource: Option<u32>,
        pub data: Data<'a>,
    }

    pub enum Node<'a> {
        Start(&'a str, Vec<Attr<'a>>),
        End(&'a str),
    }

    struct Strings {
        list: Vec<String>,
    }

    impl Strings {
        fn index(&mut self, text: &str) -> u32 {
            match self.list.iter().position(|s| s == text) {
                Some(ix) => ix as u32,
                None => {
                    self.list.push(text.to_owned());
                    (self.list.len() - 1) as u32
                }
            }
        }
    }

    fn chunk(kind: u16, header: u16, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(kind.to_le_bytes());
        out.extend(header.to_le_bytes());
        out.extend(((body.len() + 8) as u32).to_le_bytes());
        out.extend(body);
        out
    }

    /// The bytes of a document with the android namespace on the root.
    /// `strip_names` writes empty attribute names (as shrinkers do),
    /// leaving only the resource map.
    pub fn document(nodes: &[Node<'_>], utf8: bool, strip_names: bool) -> Vec<u8> {
        const NS: &str = super::ANDROID_NS;
        // Attribute names with resource IDs first, in the order of the map.
        let mut strings = Strings { list: Vec::new() };
        let mut map = Vec::new();
        for node in nodes {
            if let Node::Start(_, attrs) = node {
                for attr in attrs {
                    if let Some(id) = attr.resource
                        && !map.contains(&id)
                    {
                        map.push(id);
                        strings.list.push(if strip_names { format!("\u{0}{}", map.len()) } else { attr.name.to_owned() });
                    }
                }
            }
        }
        let name_index = |strings: &mut Strings, map: &[u32], attr: &Attr<'_>| match attr.resource {
            Some(id) => map.iter().position(|m| *m == id).unwrap() as u32,
            None => strings.index(attr.name),
        };
        let prefix = strings.index("android");
        let uri = strings.index(NS);
        let mut body = Vec::new();
        let node = |line: u32| {
            let mut out = Vec::new();
            out.extend(line.to_le_bytes());
            out.extend(u32::MAX.to_le_bytes());
            out
        };
        let mut ns = node(1);
        ns.extend(prefix.to_le_bytes());
        ns.extend(uri.to_le_bytes());
        body.extend(chunk(0x0100, 16, &ns));
        for (line, item) in nodes.iter().enumerate() {
            let line = line as u32 + 2;
            match item {
                Node::Start(name, attrs) => {
                    let mut out = node(line);
                    out.extend(u32::MAX.to_le_bytes());
                    out.extend(strings.index(name).to_le_bytes());
                    for half in [20u16, 20, attrs.len() as u16, 0, 0, 0] {
                        out.extend(half.to_le_bytes());
                    }
                    for attr in attrs {
                        out.extend(if attr.android { uri } else { u32::MAX }.to_le_bytes());
                        out.extend(name_index(&mut strings, &map, attr).to_le_bytes());
                        let (raw, kind, data) = match attr.data {
                            Data::Str(text) => {
                                let ix = strings.index(text);
                                (ix, 0x03u8, ix)
                            }
                            Data::Typed(kind, data) => (u32::MAX, kind, data),
                        };
                        out.extend(raw.to_le_bytes());
                        out.extend(8u16.to_le_bytes());
                        out.push(0);
                        out.push(kind);
                        out.extend(data.to_le_bytes());
                    }
                    body.extend(chunk(0x0102, 16, &out));
                }
                Node::End(name) => {
                    let mut out = node(line);
                    out.extend(u32::MAX.to_le_bytes());
                    out.extend(strings.index(name).to_le_bytes());
                    body.extend(chunk(0x0103, 16, &out));
                }
            }
        }
        let mut ns = node(99);
        ns.extend(prefix.to_le_bytes());
        ns.extend(uri.to_le_bytes());
        body.extend(chunk(0x0101, 16, &ns));
        // The pool.
        let mut data = Vec::new();
        let mut offsets = Vec::new();
        for text in &strings.list {
            let text = if text.starts_with('\u{0}') { "" } else { text.as_str() };
            offsets.push(data.len() as u32);
            if utf8 {
                let units = text.encode_utf16().count();
                for length in [units, text.len()] {
                    if length > 0x7f {
                        data.push(0x80 | (length >> 8) as u8);
                    }
                    data.push(length as u8);
                }
                data.extend(text.as_bytes());
                data.push(0);
            } else {
                let units: Vec<u16> = text.encode_utf16().collect();
                data.extend((units.len() as u16).to_le_bytes());
                for unit in units {
                    data.extend(unit.to_le_bytes());
                }
                data.extend(0u16.to_le_bytes());
            }
        }
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let mut pool = Vec::new();
        pool.extend((strings.list.len() as u32).to_le_bytes());
        pool.extend(0u32.to_le_bytes());
        pool.extend(if utf8 { 0x100u32 } else { 0 }.to_le_bytes());
        pool.extend((28 + offsets.len() as u32 * 4).to_le_bytes());
        pool.extend(0u32.to_le_bytes());
        for offset in offsets {
            pool.extend(offset.to_le_bytes());
        }
        pool.extend(data);
        let mut file = chunk(0x0001, 28, &pool);
        let map: Vec<u8> = map.iter().flat_map(|id| id.to_le_bytes()).collect();
        file.extend(chunk(0x0180, 8, &map));
        file.extend(body);
        chunk(0x0003, 8, &file)
    }
}

#[cfg(test)]
mod tests {
    use super::build::{Attr, Data, Node};
    use super::*;

    fn android<'a>(name: &'a str, resource: u32, data: Data<'a>) -> Attr<'a> {
        Attr { android: true, name, resource: Some(resource), data }
    }

    fn sample() -> Vec<Node<'static>> {
        vec![
            Node::Start(
                "manifest",
                vec![
                    android("versionCode", 0x0101_021b, Data::Typed(0x10, 7)),
                    android("versionName", 0x0101_021c, Data::Str("1.0.7")),
                    Attr { android: false, name: "package", resource: None, data: Data::Str("com.example.notes") },
                ],
            ),
            Node::Start("uses-sdk", vec![android("minSdkVersion", 0x0101_020c, Data::Typed(0x10, 24))]),
            Node::End("uses-sdk"),
            Node::Start("application", vec![android("label", 0x0101_0001, Data::Typed(0x01, 0x7f0f_0001))]),
            Node::Start(
                "receiver",
                vec![
                    android("name", 0x0101_0003, Data::Str(".sync.SyncService")),
                    android("exported", 0x0101_0010, Data::Typed(0x12, 0xffff_ffff)),
                ],
            ),
            Node::Start("intent-filter", vec![]),
            Node::Start("action", vec![android("name", 0x0101_0003, Data::Str("com.example.notes.SYNC"))]),
            Node::End("action"),
            Node::End("intent-filter"),
            Node::End("receiver"),
            Node::End("application"),
            Node::End("manifest"),
        ]
    }

    #[test]
    fn a_manifest_decodes_from_either_string_encoding() {
        for utf8 in [false, true] {
            let document = parse(&build::document(&sample(), utf8, false)).unwrap();
            assert_eq!(document.namespaces, [("android".to_owned(), ANDROID_NS.to_owned())]);
            let names: Vec<(&str, usize)> = document.elements.iter().map(|e| (e.name.as_str(), e.depth)).collect();
            assert_eq!(names, [("manifest", 0), ("uses-sdk", 1), ("application", 1), ("receiver", 2), ("intent-filter", 3), ("action", 4)]);
            let root = document.root().unwrap();
            assert_eq!(root.android("versionCode"), Some(&Value::Int(7)));
            assert_eq!(root.plain("package"), Some(&Value::String("com.example.notes".into())));
            assert_eq!(document.elements[2].android("label"), Some(&Value::Reference(0x7f0f_0001)));
            assert_eq!(document.elements[3].android("exported"), Some(&Value::Boolean(true)));
            assert_eq!(document.elements[3].attributes[0].resource_id, Some(0x0101_0003));
            assert_eq!(root.descendants, 5);
            assert_eq!(document.children(0).collect::<Vec<_>>(), [1, 2]);
            assert_eq!(document.children(2).collect::<Vec<_>>(), [3]);
        }
    }

    #[test]
    fn the_document_reads_back_as_xml() {
        let document = parse(&build::document(&sample(), false, false)).unwrap();
        let lines: Vec<String> = document.xml_lines().iter().map(|line| format!("{}{}", "  ".repeat(line.depth), line.text)).collect();
        assert_eq!(
            lines,
            [
                "<manifest xmlns:android=\"http://schemas.android.com/apk/res/android\" android:versionCode=\"7\" android:versionName=\"1.0.7\" package=\"com.example.notes\">",
                "  <uses-sdk android:minSdkVersion=\"24\"/>",
                "  <application android:label=\"@0x7f0f0001\">",
                "    <receiver android:name=\".sync.SyncService\" android:exported=\"true\">",
                "      <intent-filter>",
                "        <action android:name=\"com.example.notes.SYNC\"/>",
                "      </intent-filter>",
                "    </receiver>",
                "  </application>",
                "</manifest>",
            ]
        );
    }

    #[test]
    fn stripped_attribute_names_come_from_the_resource_map() {
        let document = parse(&build::document(&sample(), true, true)).unwrap();
        let receiver = &document.elements[3];
        assert_eq!(receiver.android("name"), Some(&Value::String(".sync.SyncService".into())));
        assert_eq!(receiver.android("exported"), Some(&Value::Boolean(true)));
    }

    #[test]
    fn typed_values_print_as_aapt_does() {
        assert_eq!(Value::Hex(0x20).to_string(), "0x20");
        assert_eq!(Value::Color(0xff11_2233, 0x1c).to_string(), "#ff112233");
        assert_eq!(Value::Color(0xff11_2233, 0x1d).to_string(), "#112233");
        assert_eq!(Value::Attribute(0x7f01_0001).to_string(), "?0x7f010001");
        // 16dp: mantissa 16 << 8, radix 0, unit 1.
        let data = Bytes(&[8, 0, 0, 0x05, 0x01, 0x10, 0, 0]);
        let pool = Pool { strings: Vec::new() };
        assert_eq!(value(&data, 0, NO_INDEX, &pool).unwrap().to_string(), "16dp");
    }

    #[test]
    fn hostile_files_fail_with_a_reason_instead_of_panicking() {
        let good = build::document(&sample(), false, false);
        assert!(parse(b"<manifest/>").is_err(), "text XML is not binary XML");
        assert!(parse(&[]).is_err());
        for cut in [8, 40, good.len() / 2, good.len() - 3] {
            let _ = parse(&good[..cut]);
        }
        // Every single-byte corruption either decodes or fails cleanly.
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 0xff;
            let _ = parse(&bad);
        }
        let mut huge = good.clone();
        huge[8 + 8..8 + 12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse(&huge).is_err(), "a huge string count is refused");
    }
}
