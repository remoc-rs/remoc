use serde::{Deserialize, Serialize};

use super::{Codec, DeserializationError, SerializationError};

/// XML codec.
///
/// See [serde-xml-rs](https://docs.rs/serde-xml-rs) for details.
///
/// XML is a hierarchical text format, which imposes limitations compared
/// to formats like JSON:
///
/// * the root of a message must be a struct, enum, or newtype; primitive
///   values such as numbers or strings cannot form a message by themselves;
/// * map keys are encoded as element names and thus must be strings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Xml;

impl Codec for Xml {
    const NAME: &'static str = "Xml";

    fn serialize<Writer, Item>(writer: Writer, item: &Item) -> Result<(), super::SerializationError>
    where
        Writer: std::io::Write,
        Item: serde::Serialize,
    {
        serde_xml_rs::to_writer(writer, item).map_err(SerializationError::new)
    }

    fn deserialize<Reader, Item>(reader: Reader) -> Result<Item, super::DeserializationError>
    where
        Reader: std::io::Read,
        Item: serde::de::DeserializeOwned,
    {
        serde_xml_rs::from_reader(reader).map_err(DeserializationError::new)
    }
}
