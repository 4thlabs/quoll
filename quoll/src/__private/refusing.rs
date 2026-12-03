//! The base of a serializer that takes only some values, as one that writes a value's text or looks at its fields:
//! the error of a value it does not take, and the methods of what it refuses.
//!
//! Each serializer keeps its own methods for what it takes: what they do differs.

use std::fmt;

use serde::ser;

/// What a serializer that takes only some values gives for one it does not take. The caller reads it as "not this
/// kind of value", and never shows it.
#[derive(Debug)]
pub(crate) struct NotTaken;

impl fmt::Display for NotTaken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the serializer does not take this value")
    }
}

impl std::error::Error for NotTaken {}

impl ser::Error for NotTaken {
    fn custom<T: fmt::Display>(_message: T) -> Self {
        Self
    }
}

/// The listed methods of a serializer, with their argument types, each refusing its value with [`NotTaken`].
macro_rules! not_taken {
    ($($method:ident($($arg:ty),*);)*) => {
        $(
            fn $method(self, $(_: $arg),*) -> Result<Self::Ok, Self::Error> {
                Err($crate::__private::refusing::NotTaken)
            }
        )*
    };
}

/// The methods of a serializer for a sequence, a tuple, a tuple struct and a variant that holds values, each refusing
/// its value with [`NotTaken`]: none of them is one piece of text, nor a struct or a map to look into.
macro_rules! not_taken_compounds {
    () => {
        fn serialize_seq(self, _len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }

        fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }

        fn serialize_tuple_struct(
            self,
            _name: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeTupleStruct, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }

        fn serialize_tuple_variant(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeTupleVariant, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }

        fn serialize_struct_variant(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeStructVariant, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }

        fn serialize_newtype_variant<T: ::serde::Serialize + ?Sized>(
            self,
            _name: &'static str,
            _index: u32,
            _variant: &'static str,
            _value: &T,
        ) -> Result<Self::Ok, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }
    };
}

/// The methods of a serializer for a map and a struct, each refusing its value with [`NotTaken`].
macro_rules! not_taken_map_and_struct {
    () => {
        fn serialize_map(self, _len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }

        fn serialize_struct(
            self,
            _name: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeStruct, Self::Error> {
            Err($crate::__private::refusing::NotTaken)
        }
    };
}

pub(crate) use {not_taken, not_taken_compounds, not_taken_map_and_struct};
