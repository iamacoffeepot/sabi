//! A small program over `serde` alone, with its derives: values of derived types go out through a serializer
//! written here into a small tree of values, are printed, and come back through a deserializer written here
//! (built on `serde::de::value`); the program prints both and whether they are equal. A struct, a renamed field,
//! a default, a skipped field, an option, a sequence, a map, unit variants and an internally tagged enum are
//! all on the way.
use std::collections::BTreeMap;
use std::fmt;

use serde::de::value::{Error, MapDeserializer, SeqDeserializer};
use serde::de::{self, IntoDeserializer, Visitor};
use serde::ser::{self, Serialize};
use serde::{Deserialize, forward_to_deserialize_any};

#[derive(Debug, Clone, PartialEq)]
enum Value {
    Unit,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
}

impl fmt::Display for Value {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Unit => write!(out, "()"),
            Value::Bool(value) => write!(out, "{value}"),
            Value::Int(value) => write!(out, "{value}"),
            Value::Float(value) => write!(out, "{value:?}"),
            Value::Text(value) => write!(out, "{value:?}"),
            Value::List(items) => {
                let items: Vec<String> = items.iter().map(Value::to_string).collect();
                write!(out, "[{}]", items.join(","))
            }
            Value::Map(entries) => {
                let entries: Vec<String> = entries.iter().map(|(key, value)| format!("{key}={value}")).collect();
                write!(out, "{{{}}}", entries.join(","))
            }
        }
    }
}

struct Out;

struct Items(Vec<Value>);

struct Fields(Vec<(String, Value)>, Option<String>);

impl ser::SerializeSeq for Items {
    type Ok = Value;
    type Error = Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.0.push(value.serialize(Out)?);
        Ok(())
    }
    fn end(self) -> Result<Value, Error> {
        Ok(Value::List(self.0))
    }
}

impl ser::SerializeTuple for Items {
    type Ok = Value;
    type Error = Error;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeSeq::serialize_element(self, value)
    }
    fn end(self) -> Result<Value, Error> {
        ser::SerializeSeq::end(self)
    }
}

impl ser::SerializeTupleStruct for Items {
    type Ok = Value;
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        ser::SerializeSeq::serialize_element(self, value)
    }
    fn end(self) -> Result<Value, Error> {
        ser::SerializeSeq::end(self)
    }
}

impl ser::SerializeMap for Fields {
    type Ok = Value;
    type Error = Error;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Error> {
        let Value::Text(key) = key.serialize(Out)? else {
            return Err(ser::Error::custom("a map key that is not text"));
        };
        self.1 = Some(key);
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let key = self.1.take().ok_or_else(|| <Error as ser::Error>::custom("a value before its key"))?;
        self.0.push((key, value.serialize(Out)?));
        Ok(())
    }
    fn end(self) -> Result<Value, Error> {
        Ok(Value::Map(self.0))
    }
}

impl ser::SerializeStruct for Fields {
    type Ok = Value;
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, value: &T) -> Result<(), Error> {
        self.0.push((key.to_string(), value.serialize(Out)?));
        Ok(())
    }
    fn end(self) -> Result<Value, Error> {
        Ok(Value::Map(self.0))
    }
}

macro_rules! integers {
    ($($method:ident: $type:ty),*) => {
        $(fn $method(self, value: $type) -> Result<Value, Error> {
            i64::try_from(value).map(Value::Int).map_err(|_| ser::Error::custom("an integer out of range"))
        })*
    };
}

impl ser::Serializer for Out {
    type Ok = Value;
    type Error = Error;
    type SerializeSeq = Items;
    type SerializeTuple = Items;
    type SerializeTupleStruct = Items;
    type SerializeTupleVariant = ser::Impossible<Value, Error>;
    type SerializeMap = Fields;
    type SerializeStruct = Fields;
    type SerializeStructVariant = ser::Impossible<Value, Error>;

    integers!(serialize_i8: i8, serialize_i16: i16, serialize_i32: i32, serialize_i64: i64,
              serialize_u8: u8, serialize_u16: u16, serialize_u32: u32, serialize_u64: u64);

    fn serialize_bool(self, value: bool) -> Result<Value, Error> {
        Ok(Value::Bool(value))
    }
    fn serialize_f32(self, value: f32) -> Result<Value, Error> {
        Ok(Value::Float(f64::from(value)))
    }
    fn serialize_f64(self, value: f64) -> Result<Value, Error> {
        Ok(Value::Float(value))
    }
    fn serialize_char(self, value: char) -> Result<Value, Error> {
        Ok(Value::Text(value.to_string()))
    }
    fn serialize_str(self, value: &str) -> Result<Value, Error> {
        Ok(Value::Text(value.to_string()))
    }
    fn serialize_bytes(self, value: &[u8]) -> Result<Value, Error> {
        Ok(Value::List(value.iter().map(|byte| Value::Int(i64::from(*byte))).collect()))
    }
    fn serialize_none(self) -> Result<Value, Error> {
        Ok(Value::Unit)
    }
    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Value, Error> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<Value, Error> {
        Ok(Value::Unit)
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<Value, Error> {
        Ok(Value::Unit)
    }
    fn serialize_unit_variant(self, _name: &'static str, _index: u32, variant: &'static str) -> Result<Value, Error> {
        Ok(Value::Text(variant.to_string()))
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _name: &'static str, value: &T) -> Result<Value, Error> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Value, Error> {
        Ok(Value::Map(vec![(variant.to_string(), value.serialize(self)?)]))
    }
    fn serialize_seq(self, length: Option<usize>) -> Result<Items, Error> {
        Ok(Items(Vec::with_capacity(length.unwrap_or(0))))
    }
    fn serialize_tuple(self, length: usize) -> Result<Items, Error> {
        Ok(Items(Vec::with_capacity(length)))
    }
    fn serialize_tuple_struct(self, _name: &'static str, length: usize) -> Result<Items, Error> {
        Ok(Items(Vec::with_capacity(length)))
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        _length: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        Err(ser::Error::custom("tuple variants are not used here"))
    }
    fn serialize_map(self, _length: Option<usize>) -> Result<Fields, Error> {
        Ok(Fields(Vec::new(), None))
    }
    fn serialize_struct(self, _name: &'static str, _length: usize) -> Result<Fields, Error> {
        Ok(Fields(Vec::new(), None))
    }
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        _length: usize,
    ) -> Result<Self::SerializeStructVariant, Error> {
        Err(ser::Error::custom("struct variants are not used here"))
    }
}

impl<'de> IntoDeserializer<'de, Error> for Value {
    type Deserializer = Value;
    fn into_deserializer(self) -> Value {
        self
    }
}

impl<'de> de::Deserializer<'de> for Value {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self {
            Value::Unit => visitor.visit_unit(),
            Value::Bool(value) => visitor.visit_bool(value),
            Value::Int(value) => visitor.visit_i64(value),
            Value::Float(value) => visitor.visit_f64(value),
            Value::Text(value) => visitor.visit_string(value),
            Value::List(items) => visitor.visit_seq(SeqDeserializer::new(items.into_iter())),
            Value::Map(entries) => visitor.visit_map(MapDeserializer::new(entries.into_iter())),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match self {
            Value::Unit => visitor.visit_none(),
            other => visitor.visit_some(other),
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        match self {
            Value::Text(variant) => visitor.visit_enum(variant.into_deserializer()),
            _ => Err(de::Error::custom("only unit variants are read here")),
        }
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit unit_struct
        newtype_struct seq tuple tuple_struct map struct identifier ignored_any
    }
}

#[derive(serde::Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
enum Colour {
    DeepRed,
    Green,
    PaleBlue,
}

#[derive(serde::Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "shape")]
enum Shape {
    Circle { radius: f64 },
    Square { side: u32, colour: Colour },
}

#[derive(serde::Serialize, Deserialize, Debug, PartialEq)]
struct Drawing {
    #[serde(rename = "title")]
    name: String,
    width: u32,
    height: i16,
    visible: bool,
    #[serde(default)]
    layers: u8,
    #[serde(skip)]
    cache: Vec<u8>,
    note: Option<String>,
    missing: Option<i32>,
    palette: Vec<Colour>,
    counts: BTreeMap<String, u64>,
    shapes: Vec<Shape>,
}

fn main() {
    let drawing = Drawing {
        name: "tree of crates".to_string(),
        width: 640,
        height: -480,
        visible: true,
        layers: 3,
        cache: vec![1, 2, 3],
        note: Some("serde_derive through the pipeline".to_string()),
        missing: None,
        palette: vec![Colour::PaleBlue, Colour::DeepRed, Colour::Green],
        counts: [("lines", 200_000u64), ("crates", 15), ("units", 0)]
            .into_iter()
            .map(|(name, count)| (name.to_string(), count))
            .collect(),
        shapes: vec![
            Shape::Circle { radius: 2.5 },
            Shape::Square { side: 7, colour: Colour::Green },
        ],
    };

    let value = drawing.serialize(Out).expect("serialized");
    println!("out {value}");
    let back = Drawing::deserialize(value.clone()).expect("deserialized");
    println!("back {back:?}");
    let expected = Drawing { cache: Vec::new(), ..drawing };
    let equal = back == expected;
    println!("equal={equal}");

    let Value::Map(mut fields) = value else { unreachable!("a struct serializes to a map") };
    fields.retain(|(name, _)| name != "layers");
    let defaulted = Drawing::deserialize(Value::Map(fields)).expect("deserialized without layers");
    println!("defaulted layers={}", defaulted.layers);

    let refused = Drawing::deserialize(Value::Map(vec![("title".to_string(), Value::Int(3))]));
    let message = refused.map(|_| String::new()).unwrap_or_else(|error| error.to_string());
    println!("refused: {message}");

    std::process::exit(if equal { 41 } else { 1 });
}
