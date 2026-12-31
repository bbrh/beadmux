//! Helpers to read the JSON Lines files of the providers.
//!
//! The record types below keep only the fields that the history uses. They
//! skip each other value without a copy, so a large tool result or an
//! image in a record costs no memory. A field of another JSON type than
//! the expected one counts as a missing field.

use std::fmt;
use std::io::{self, BufRead};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::{Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

/// The longest line that the reader parses, in bytes. A longer line is
/// skipped: it holds a tool payload, not a prompt or a reply.
pub(crate) const LINE_LIMIT: usize = 16 * 1024 * 1024;

/// One step of [`Lines::next_line`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step<'a> {
    /// A line without its line break. `complete` is false for a last line
    /// without a line break.
    Line { bytes: &'a [u8], complete: bool },
    /// A line longer than the limit. The reader skipped it.
    TooLong,
    /// The end of the file.
    End,
}

/// Reads lines of a limited length.
pub(crate) struct Lines<R> {
    reader: R,
    limit: usize,
    buf: Vec<u8>,
}

impl<R: BufRead> Lines<R> {
    pub(crate) fn new(reader: R) -> Self {
        Self::with_limit(reader, LINE_LIMIT)
    }

    pub(crate) fn with_limit(reader: R, limit: usize) -> Self {
        Self {
            reader,
            limit,
            buf: Vec::new(),
        }
    }

    /// Reads the next line.
    pub(crate) fn next_line(&mut self) -> io::Result<Step<'_>> {
        self.buf.clear();
        let mut too_long = false;
        let mut seen = false;
        loop {
            let chunk = self.reader.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            seen = true;
            let (part, used, done) = match chunk.iter().position(|b| *b == b'\n') {
                Some(i) => (&chunk[..i], i + 1, true),
                None => (chunk, chunk.len(), false),
            };
            if !too_long {
                if self.buf.len() + part.len() > self.limit {
                    too_long = true;
                    self.buf.clear();
                } else {
                    self.buf.extend_from_slice(part);
                }
            }
            self.reader.consume(used);
            if done {
                return Ok(if too_long {
                    Step::TooLong
                } else {
                    Step::Line {
                        bytes: &self.buf,
                        complete: true,
                    }
                });
            }
        }
        Ok(match (seen, too_long) {
            (false, _) => Step::End,
            (true, true) => Step::TooLong,
            (true, false) => Step::Line {
                bytes: &self.buf,
                complete: false,
            },
        })
    }
}

/// Parses a time of a record: RFC 3339 text.
pub(crate) fn parse_time(text: Option<&str>) -> Option<DateTime<Utc>> {
    let time = DateTime::parse_from_rfc3339(text?.trim()).ok()?;
    Some(time.with_timezone(&Utc))
}

/// A string field. A value of another type gives `None`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Str(pub Option<String>);

impl Str {
    pub(crate) fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

/// A flag field. Only the JSON value `true` gives true.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Flag(pub bool);

/// A time field in milliseconds after the Unix epoch. A value of another
/// type gives `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Millis(pub Option<i64>);

impl Millis {
    pub(crate) fn time(self) -> Option<DateTime<Utc>> {
        DateTime::from_timestamp_millis(self.0?)
    }
}

impl<'de> Deserialize<'de> for Millis {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        // A time can have a fraction of a millisecond.
        let millis = value.as_i64().or(value.as_f64().map(|f| f as i64));
        Ok(Millis(millis))
    }
}

/// The text blocks of a content field: a string, or a list of blocks. A
/// block is a text block when its `type` is in the list of the reader.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Blocks(pub Vec<Block>);

/// One block of a content list: its `type` and its `text`. A block without
/// a `text` string, for example a tool call, has `text: None`.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Block {
    pub kind: Option<String>,
    pub text: Option<String>,
}

impl Blocks {
    /// The texts of the blocks with a type in `kinds`. A content string
    /// has the type `text`.
    pub(crate) fn texts<'a>(&'a self, kinds: &'a [&str]) -> impl Iterator<Item = &'a str> {
        self.0.iter().filter_map(move |block| {
            let kind = block.kind.as_deref()?;
            kinds
                .contains(&kind)
                .then_some(block.text.as_deref())
                .flatten()
        })
    }
}

/// Reads and drops the rest of a list.
fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

/// Reads and drops the rest of an object.
fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

/// The visitor methods that give the default value for a JSON value of a
/// type that the field does not use.
macro_rules! other_values_give_default {
    () => {
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON value")
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(Self::Value::default())
        }
    };
}

impl<'de> Deserialize<'de> for Str {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Str;
            other_values_give_default!();
            fn visit_str<E>(self, v: &str) -> Result<Str, E> {
                Ok(Str(Some(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Str, E> {
                Ok(Str(Some(v)))
            }
            fn visit_bool<E>(self, _: bool) -> Result<Str, E> {
                Ok(Str(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Str, A::Error> {
                drain_seq(seq).map(|()| Str(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Str, A::Error> {
                drain_map(map).map(|()| Str(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for Flag {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Flag;
            other_values_give_default!();
            fn visit_bool<E>(self, v: bool) -> Result<Flag, E> {
                Ok(Flag(v))
            }
            fn visit_str<E>(self, _: &str) -> Result<Flag, E> {
                Ok(Flag(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Flag, A::Error> {
                drain_seq(seq).map(|()| Flag(false))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Flag, A::Error> {
                drain_map(map).map(|()| Flag(false))
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for Block {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Block;
            other_values_give_default!();
            fn visit_bool<E>(self, _: bool) -> Result<Block, E> {
                Ok(Block::default())
            }
            fn visit_str<E>(self, _: &str) -> Result<Block, E> {
                Ok(Block::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Block, A::Error> {
                drain_seq(seq).map(|()| Block::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Block, A::Error> {
                let mut block = Block::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "type" => block.kind = map.next_value::<Str>()?.0,
                        "text" => block.text = map.next_value::<Str>()?.0,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(block)
            }
        }
        deserializer.deserialize_any(V)
    }
}

impl<'de> Deserialize<'de> for Blocks {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Blocks;
            other_values_give_default!();
            fn visit_bool<E>(self, _: bool) -> Result<Blocks, E> {
                Ok(Blocks::default())
            }
            fn visit_str<E>(self, v: &str) -> Result<Blocks, E> {
                Ok(Blocks(vec![Block {
                    kind: Some("text".to_owned()),
                    text: Some(v.to_owned()),
                }]))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Blocks, A::Error> {
                let mut blocks = Vec::new();
                while let Some(block) = seq.next_element::<Block>()? {
                    blocks.push(block);
                }
                Ok(Blocks(blocks))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Blocks, A::Error> {
                drain_map(map).map(|()| Blocks::default())
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[derive(Debug, Default, Deserialize)]
    struct Record {
        #[serde(default)]
        name: Str,
        #[serde(default)]
        flag: Flag,
        #[serde(default)]
        content: Blocks,
    }

    #[test]
    fn a_field_of_another_type_counts_as_missing() {
        let record: Record = serde_json::from_str(
            r#"{"name": {"deep": [1, {"x": null}]}, "flag": "yes", "content": 7, "more": [1, 2]}"#,
        )
        .unwrap();
        assert_eq!(record.name, Str(None));
        assert_eq!(record.flag, Flag(false));
        assert_eq!(record.content, Blocks::default());
        let record: Record =
            serde_json::from_str(r#"{"name": null, "flag": null, "content": null}"#).unwrap();
        assert_eq!(record.name, Str(None));
        let record: Record = serde_json::from_str(r#"{"name": "n", "flag": true}"#).unwrap();
        assert_eq!(record.name.as_deref(), Some("n"));
        assert_eq!(record.flag, Flag(true));
    }

    #[test]
    fn content_is_a_string_or_a_list_of_blocks() {
        let record: Record = serde_json::from_str(r#"{"content": "plain"}"#).unwrap();
        assert_eq!(
            record.content.texts(&["text"]).collect::<Vec<_>>(),
            ["plain"]
        );
        let json = r#"{"content": [
            {"type": "thinking", "thinking": "secret", "signature": "s"},
            {"type": "text", "text": "one"},
            {"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": "ls", "text": "x"}},
            {"type": "tool_result", "content": [{"type": "text", "text": "payload"}]},
            "a string", 5, null, ["x"],
            {"type": "text", "text": 9},
            {"type": "output_text", "text": "two"}
        ]}"#;
        let record: Record = serde_json::from_str(json).unwrap();
        assert_eq!(record.content.0.len(), 10);
        assert_eq!(record.content.texts(&["text"]).collect::<Vec<_>>(), ["one"]);
        assert_eq!(
            record
                .content
                .texts(&["text", "output_text"])
                .collect::<Vec<_>>(),
            ["one", "two"]
        );
    }

    #[test]
    fn lines_have_a_limit_and_the_last_line_can_be_partial() {
        let text = "one\n\nthis line is long\ntwo\npart";
        let mut lines = Lines::with_limit(BufReader::with_capacity(4, text.as_bytes()), 6);
        let mut seen = Vec::new();
        loop {
            match lines.next_line().unwrap() {
                Step::Line { bytes, complete } => {
                    seen.push(format!("{}:{complete}", String::from_utf8_lossy(bytes)));
                }
                Step::TooLong => seen.push("long".to_owned()),
                Step::End => break,
            }
        }
        assert_eq!(
            seen,
            ["one:true", ":true", "long", "two:true", "part:false"]
        );
        let mut empty = Lines::new(BufReader::new(&b""[..]));
        assert_eq!(empty.next_line().unwrap(), Step::End);
        let mut long_end = Lines::with_limit(BufReader::new(&b"0123456789"[..]), 4);
        assert_eq!(long_end.next_line().unwrap(), Step::TooLong);
        assert_eq!(long_end.next_line().unwrap(), Step::End);
    }

    #[test]
    fn a_time_is_rfc_3339_text() {
        let time = parse_time(Some("2026-11-02T10:14:03.120Z")).unwrap();
        assert_eq!(time.to_rfc3339(), "2026-11-02T10:14:03.120+00:00");
        let offset = parse_time(Some("2026-11-02T12:14:03+02:00")).unwrap();
        assert_eq!(offset.to_rfc3339(), "2026-11-02T10:14:03+00:00");
        assert_eq!(parse_time(Some("yesterday")), None);
        assert_eq!(parse_time(None), None);
        let millis = |json: &str| serde_json::from_str::<Millis>(json).unwrap().time();
        let time = millis("1795165201500").unwrap();
        assert_eq!(time.to_rfc3339(), "2026-11-20T09:00:01.500+00:00");
        assert_eq!(millis("1795165201500.7"), Some(time));
        for other in ["null", "\"x\"", "{}", "[1]", "1e300"] {
            assert_eq!(millis(other), None, "{other}");
        }
    }
}
