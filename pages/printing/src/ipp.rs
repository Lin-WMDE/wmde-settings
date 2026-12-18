// SPDX-License-Identifier: GPL-3.0-only

//! IPP/2.0 messages, RFC 8010: the binary form of requests and responses.
//!
//! A message is a version, an operation or status code, a request id, groups of attributes and
//! the document data after the end tag. An attribute has a value tag and one or more values;
//! a value that follows with an empty name belongs to the attribute before it. A collection is
//! a begin tag, member names each followed by the member's values, and an end tag.

/// Delimiter and value tags.
pub mod tag {
    pub const OPERATION: u8 = 0x01;
    pub const JOB: u8 = 0x02;
    pub const END: u8 = 0x03;
    pub const PRINTER: u8 = 0x04;
    pub const SUBSCRIPTION: u8 = 0x06;

    pub const INTEGER: u8 = 0x21;
    pub const BOOLEAN: u8 = 0x22;
    pub const ENUM: u8 = 0x23;
    pub const RANGE: u8 = 0x33;
    pub const RESOLUTION: u8 = 0x32;
    pub const BEGIN_COLLECTION: u8 = 0x34;
    pub const TEXT_WITH_LANGUAGE: u8 = 0x35;
    pub const NAME_WITH_LANGUAGE: u8 = 0x36;
    pub const END_COLLECTION: u8 = 0x37;
    pub const TEXT: u8 = 0x41;
    pub const NAME: u8 = 0x42;
    pub const KEYWORD: u8 = 0x44;
    pub const URI: u8 = 0x45;
    pub const CHARSET: u8 = 0x47;
    pub const LANGUAGE: u8 = 0x48;
    pub const MIME_TYPE: u8 = 0x49;
    pub const MEMBER_NAME: u8 = 0x4a;
}

/// Status codes below this one are success.
pub const STATUS_ERROR: u16 = 0x0400;
pub const STATUS_NOT_FOUND: u16 = 0x0406;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// `integer` and `enum`.
    Integer(i32),
    Boolean(bool),
    /// Every string type, with or without a language.
    Text(String),
    Range(i32, i32),
    Resolution(i32, i32, u8),
    Collection(Vec<Attribute>),
    /// `octetString`, `dateTime` and types this module does not read.
    Bytes(Vec<u8>),
    /// An out-of-band value: `unsupported`, `unknown`, `no-value`.
    None,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub tag: u8,
    pub values: Vec<Value>,
}

impl Attribute {
    pub fn new(tag: u8, name: &str, values: Vec<Value>) -> Self {
        Self {
            name: name.to_owned(),
            tag,
            values,
        }
    }

    pub fn text(&self) -> Option<&str> {
        self.texts().next()
    }

    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.values.iter().filter_map(|value| match value {
            Value::Text(text) => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn integer(&self) -> Option<i32> {
        self.integers().next()
    }

    pub fn integers(&self) -> impl Iterator<Item = i32> + '_ {
        self.values.iter().filter_map(|value| match value {
            Value::Integer(number) => Some(*number),
            _ => None,
        })
    }

    pub fn boolean(&self) -> Option<bool> {
        self.values.iter().find_map(|value| match value {
            Value::Boolean(flag) => Some(*flag),
            _ => None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub tag: u8,
    pub attributes: Vec<Attribute>,
}

impl Group {
    pub fn get(&self, name: &str) -> Option<&Attribute> {
        self.attributes
            .iter()
            .find(|attribute| attribute.name == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub version: [u8; 2],
    /// The operation of a request, the status of a response.
    pub code: u16,
    pub request_id: u32,
    pub groups: Vec<Group>,
    pub data: Vec<u8>,
}

impl Message {
    pub fn new(code: u16, request_id: u32) -> Self {
        Self {
            version: [2, 0],
            code,
            request_id,
            groups: Vec::new(),
            data: Vec::new(),
        }
    }

    /// The group of this tag, added at the end if there is none.
    pub fn group_mut(&mut self, tag: u8) -> &mut Group {
        if let Some(index) = self.groups.iter().position(|group| group.tag == tag) {
            return &mut self.groups[index];
        }
        self.groups.push(Group {
            tag,
            attributes: Vec::new(),
        });
        self.groups.last_mut().expect("just pushed")
    }

    /// Adds an attribute to the group of `group`.
    pub fn add(&mut self, group: u8, tag: u8, name: &str, values: Vec<Value>) -> &mut Self {
        self.group_mut(group)
            .attributes
            .push(Attribute::new(tag, name, values));
        self
    }

    /// The groups of one tag: a response lists a group per printer or job.
    pub fn groups(&self, tag: u8) -> impl Iterator<Item = &Group> {
        self.groups.iter().filter(move |group| group.tag == tag)
    }

    /// The first attribute of this name in a group of this tag.
    pub fn get(&self, group: u8, name: &str) -> Option<&Attribute> {
        self.groups(group).find_map(|group| group.get(name))
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256 + self.data.len());
        out.extend_from_slice(&self.version);
        out.extend_from_slice(&self.code.to_be_bytes());
        out.extend_from_slice(&self.request_id.to_be_bytes());
        for group in &self.groups {
            out.push(group.tag);
            for attribute in &group.attributes {
                encode_attribute(&mut out, attribute, &attribute.name);
            }
        }
        out.push(tag::END);
        out.extend_from_slice(&self.data);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut input = Input { bytes, at: 0 };
        let version = [input.u8()?, input.u8()?];
        let code = input.u16()?;
        let request_id = input.u32()?;
        let mut groups: Vec<Group> = Vec::new();

        loop {
            let tag = input.u8()?;
            if tag == tag::END {
                break;
            }
            if tag < 0x10 {
                groups.push(Group {
                    tag,
                    attributes: Vec::new(),
                });
                continue;
            }

            let name = input.string()?;
            let value = decode_value(&mut input, tag)?;
            let group = groups
                .last_mut()
                .ok_or(DecodeError("a value before any group"))?;
            if name.is_empty() {
                group
                    .attributes
                    .last_mut()
                    .ok_or(DecodeError("an additional value without an attribute"))?
                    .values
                    .push(value);
            } else {
                group.attributes.push(Attribute {
                    name,
                    tag,
                    values: vec![value],
                });
            }
        }

        Ok(Self {
            version,
            code,
            request_id,
            groups,
            data: bytes[input.at..].to_vec(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError(pub &'static str);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "malformed IPP message: {}", self.0)
    }
}

impl std::error::Error for DecodeError {}

fn encode_attribute(out: &mut Vec<u8>, attribute: &Attribute, name: &str) {
    let values: &[Value] = if attribute.values.is_empty() {
        &[Value::None]
    } else {
        &attribute.values
    };
    for (index, value) in values.iter().enumerate() {
        let name = if index == 0 { name } else { "" };
        match value {
            Value::Collection(members) => {
                put(out, tag::BEGIN_COLLECTION, name, &[]);
                for member in members {
                    put(out, tag::MEMBER_NAME, "", member.name.as_bytes());
                    encode_attribute(out, member, "");
                }
                put(out, tag::END_COLLECTION, "", &[]);
            }
            Value::None => put(out, 0x13, name, &[]),
            value => put(
                out,
                attribute.tag,
                name,
                &encode_value(attribute.tag, value),
            ),
        }
    }
}

fn put(out: &mut Vec<u8>, tag: u8, name: &str, value: &[u8]) {
    out.push(tag);
    out.extend_from_slice(&(name.len() as u16).to_be_bytes());
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
}

fn encode_value(tag: u8, value: &Value) -> Vec<u8> {
    match value {
        Value::Integer(number) => number.to_be_bytes().to_vec(),
        Value::Boolean(flag) => vec![u8::from(*flag)],
        Value::Range(low, high) => [low.to_be_bytes(), high.to_be_bytes()].concat(),
        Value::Resolution(x, y, unit) => {
            let mut bytes = [x.to_be_bytes(), y.to_be_bytes()].concat();
            bytes.push(*unit);
            bytes
        }
        Value::Text(text) if matches!(tag, tag::TEXT_WITH_LANGUAGE | tag::NAME_WITH_LANGUAGE) => {
            let mut bytes = Vec::with_capacity(text.len() + 6);
            bytes.extend_from_slice(&2u16.to_be_bytes());
            bytes.extend_from_slice(b"en");
            bytes.extend_from_slice(&(text.len() as u16).to_be_bytes());
            bytes.extend_from_slice(text.as_bytes());
            bytes
        }
        Value::Text(text) => text.as_bytes().to_vec(),
        Value::Bytes(bytes) => bytes.clone(),
        Value::Collection(_) | Value::None => Vec::new(),
    }
}

struct Input<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Input<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .at
            .checked_add(count)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(DecodeError("cut short"))?;
        let slice = &self.bytes[self.at..end];
        self.at = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, DecodeError> {
        let bytes = self.take(2)?;
        Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        let bytes = self.take(4)?;
        Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// A length-prefixed field.
    fn field(&mut self) -> Result<&'a [u8], DecodeError> {
        let length = self.u16()? as usize;
        self.take(length)
    }

    fn string(&mut self) -> Result<String, DecodeError> {
        Ok(String::from_utf8_lossy(self.field()?).into_owned())
    }
}

fn decode_value(input: &mut Input<'_>, tag: u8) -> Result<Value, DecodeError> {
    let bytes = input.field()?;
    let int = |bytes: &[u8]| -> Result<i32, DecodeError> {
        bytes
            .try_into()
            .map(i32::from_be_bytes)
            .map_err(|_| DecodeError("a number of the wrong size"))
    };

    Ok(match tag {
        0x10..=0x1f => Value::None,
        tag::INTEGER | tag::ENUM => Value::Integer(int(bytes)?),
        tag::BOOLEAN => Value::Boolean(bytes.first().is_some_and(|byte| *byte != 0)),
        tag::RANGE if bytes.len() == 8 => Value::Range(int(&bytes[..4])?, int(&bytes[4..])?),
        tag::RESOLUTION if bytes.len() == 9 => {
            Value::Resolution(int(&bytes[..4])?, int(&bytes[4..8])?, bytes[8])
        }
        tag::BEGIN_COLLECTION => Value::Collection(decode_collection(input)?),
        tag::TEXT_WITH_LANGUAGE | tag::NAME_WITH_LANGUAGE => {
            let mut inner = Input { bytes, at: 0 };
            inner.field()?;
            Value::Text(inner.string()?)
        }
        0x40..=0x5f => Value::Text(String::from_utf8_lossy(bytes).into_owned()),
        _ => Value::Bytes(bytes.to_vec()),
    })
}

fn decode_collection(input: &mut Input<'_>) -> Result<Vec<Attribute>, DecodeError> {
    let mut members: Vec<Attribute> = Vec::new();
    loop {
        let tag = input.u8()?;
        // The name of a member value is always empty.
        input.field()?;
        match tag {
            tag::END_COLLECTION => {
                input.field()?;
                return Ok(members);
            }
            tag::MEMBER_NAME => {
                let name = String::from_utf8_lossy(input.field()?).into_owned();
                members.push(Attribute {
                    name,
                    tag: 0,
                    values: Vec::new(),
                });
            }
            _ => {
                let value = decode_value(input, tag)?;
                let member = members
                    .last_mut()
                    .ok_or(DecodeError("a collection value without a member name"))?;
                if member.values.is_empty() {
                    member.tag = tag;
                }
                member.values.push(value);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(tag: u8, name: &str, value: &str) -> Attribute {
        Attribute::new(tag, name, vec![Value::Text(value.to_owned())])
    }

    #[test]
    fn a_request_encodes_as_rfc_8010_lays_it_out() {
        let mut message = Message::new(0x000b, 7);
        message
            .add(
                tag::OPERATION,
                tag::CHARSET,
                "attributes-charset",
                vec![Value::Text("utf-8".into())],
            )
            .add(
                tag::OPERATION,
                tag::KEYWORD,
                "requested-attributes",
                vec![Value::Text("a".into()), Value::Text("bc".into())],
            );

        let bytes = message.encode();
        let expected: Vec<u8> = [
            &[2, 0, 0x00, 0x0b, 0, 0, 0, 7, 0x01][..],
            &[0x47, 0, 18],
            b"attributes-charset",
            &[0, 5],
            b"utf-8",
            &[0x44, 0, 20],
            b"requested-attributes",
            &[0, 1],
            b"a",
            &[0x44, 0, 0, 0, 2],
            b"bc",
            &[0x03],
        ]
        .concat();
        assert_eq!(bytes, expected);
    }

    #[test]
    fn messages_survive_a_round_trip() {
        let mut message = Message::new(0x0000, 42);
        message
            .add(
                tag::OPERATION,
                tag::CHARSET,
                "attributes-charset",
                vec![Value::Text("utf-8".into())],
            )
            .add(
                tag::PRINTER,
                tag::NAME,
                "printer-name",
                vec![Value::Text("Office".into())],
            )
            .add(
                tag::PRINTER,
                tag::ENUM,
                "printer-state",
                vec![Value::Integer(3)],
            )
            .add(
                tag::PRINTER,
                tag::BOOLEAN,
                "printer-is-accepting-jobs",
                vec![Value::Boolean(true)],
            )
            .add(
                tag::PRINTER,
                tag::RANGE,
                "copies-supported",
                vec![Value::Range(1, 999)],
            )
            .add(
                tag::PRINTER,
                tag::BEGIN_COLLECTION,
                "media-col-default",
                vec![Value::Collection(vec![
                    Attribute::new(
                        tag::KEYWORD,
                        "media-type",
                        vec![Value::Text("stationery".into())],
                    ),
                    Attribute::new(
                        tag::BEGIN_COLLECTION,
                        "media-size",
                        vec![Value::Collection(vec![
                            Attribute::new(
                                tag::INTEGER,
                                "x-dimension",
                                vec![Value::Integer(21000)],
                            ),
                            Attribute::new(
                                tag::INTEGER,
                                "y-dimension",
                                vec![Value::Integer(29700)],
                            ),
                        ])],
                    ),
                ])],
            );
        message.data = b"%PDF".to_vec();

        let decoded = Message::decode(&message.encode()).unwrap();
        assert_eq!(decoded, message);
        assert_eq!(
            decoded
                .get(tag::PRINTER, "printer-name")
                .and_then(Attribute::text),
            Some("Office")
        );
    }

    #[test]
    fn a_second_group_of_a_tag_is_a_second_printer() {
        let mut bytes = vec![2, 0, 0, 0, 0, 0, 0, 1];
        for name in ["a", "b"] {
            bytes.push(tag::PRINTER);
            bytes.extend_from_slice(&[tag::NAME, 0, 12]);
            bytes.extend_from_slice(b"printer-name");
            bytes.extend_from_slice(&[0, 1]);
            bytes.extend_from_slice(name.as_bytes());
        }
        bytes.push(tag::END);

        let message = Message::decode(&bytes).unwrap();
        let names: Vec<&str> = message
            .groups(tag::PRINTER)
            .filter_map(|group| group.get("printer-name")?.text())
            .collect();
        assert_eq!(names, ["a", "b"]);
    }

    #[test]
    fn text_with_a_language_reads_as_text() {
        let mut bytes = vec![
            2,
            0,
            0,
            0,
            0,
            0,
            0,
            1,
            tag::JOB,
            tag::NAME_WITH_LANGUAGE,
            0,
            8,
        ];
        bytes.extend_from_slice(b"job-name");
        bytes.extend_from_slice(&[0, 9, 0, 2]);
        bytes.extend_from_slice(b"uk");
        bytes.extend_from_slice(&[0, 3]);
        bytes.extend_from_slice(b"abc");
        bytes.push(tag::END);

        let message = Message::decode(&bytes).unwrap();
        assert_eq!(
            message.get(tag::JOB, "job-name"),
            Some(&text(tag::NAME_WITH_LANGUAGE, "job-name", "abc"))
        );
    }

    #[test]
    fn a_cut_message_is_an_error_not_a_panic() {
        let mut message = Message::new(0, 1);
        message.add(
            tag::OPERATION,
            tag::TEXT,
            "status-message",
            vec![Value::Text("successful-ok".into())],
        );
        let bytes = message.encode();
        for end in 0..bytes.len() {
            assert!(Message::decode(&bytes[..end]).is_err(), "cut at {end}");
        }
        assert!(Message::decode(&[2, 0, 0, 0, 0, 0, 0, 1, 0x47, 0, 1]).is_err());
    }
}
