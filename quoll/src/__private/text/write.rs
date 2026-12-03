//! A value written as the text of one path parameter, one header or one value of a joined list: what the server's
//! `text::from_text` reads back, for every integer, a float, a `bool`, a `char`, a string or a unit variant, and a
//! newtype or an `Option` around one of them.

use serde::ser::{self, Impossible, Serialize};

use crate::__private::refusing::{
    NotTaken, not_taken, not_taken_compounds, not_taken_map_and_struct,
};

/// The text of `value`, `Some(None)` for a `None`; `None` when it is not written as one piece of text: a sequence, a
/// map, a struct.
pub(crate) fn to_text<T: Serialize + ?Sized>(value: &T) -> Option<Option<String>> {
    match value.serialize(Text) {
        Ok(Written::Text(text)) => Some(Some(text)),
        Ok(Written::Nothing) => Some(None),
        Err(NotTaken) => None,
    }
}

/// What `Text` writes: a value's text, or nothing for a `None`.
enum Written {
    Text(String),
    Nothing,
}

/// A serializer that writes a scalar as its text and refuses anything else.
struct Text;

/// Writes each listed method as `value.to_string()`.
macro_rules! display {
    ($($method:ident: $ty:ty),* $(,)?) => {
        $(
            fn $method(self, value: $ty) -> Result<Written, NotTaken> {
                Ok(Written::Text(value.to_string()))
            }
        )*
    };
}

impl ser::Serializer for Text {
    type Ok = Written;
    type Error = NotTaken;
    type SerializeSeq = Impossible<Written, NotTaken>;
    type SerializeTuple = Impossible<Written, NotTaken>;
    type SerializeTupleStruct = Impossible<Written, NotTaken>;
    type SerializeTupleVariant = Impossible<Written, NotTaken>;
    type SerializeMap = Impossible<Written, NotTaken>;
    type SerializeStruct = Impossible<Written, NotTaken>;
    type SerializeStructVariant = Impossible<Written, NotTaken>;

    display! {
        serialize_bool: bool,
        serialize_i8: i8,
        serialize_i16: i16,
        serialize_i32: i32,
        serialize_i64: i64,
        serialize_i128: i128,
        serialize_u8: u8,
        serialize_u16: u16,
        serialize_u32: u32,
        serialize_u64: u64,
        serialize_u128: u128,
        serialize_f32: f32,
        serialize_f64: f64,
        serialize_char: char,
        serialize_str: &str,
    }

    not_taken! {
        serialize_bytes(&[u8]);
        serialize_unit();
        serialize_unit_struct(&'static str);
    }

    not_taken_compounds!();
    not_taken_map_and_struct!();

    fn serialize_none(self) -> Result<Written, NotTaken> {
        Ok(Written::Nothing)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Written, NotTaken> {
        value.serialize(self)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result<Written, NotTaken> {
        Ok(Written::Text(variant.to_owned()))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<Written, NotTaken> {
        value.serialize(self)
    }
}
