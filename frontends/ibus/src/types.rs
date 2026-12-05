//! IBus D-Bus wire types.
//!
//! IBus serialises every UI object as a GVariant structure whose first two members are the
//! serialisable name and an attachment dictionary, followed by the object's own fields:
//!
//! * `IBusText`      `(sa{sv}sv)`   — text, then its `IBusAttrList` as a variant
//! * `IBusAttrList`  `(sa{sv}av)`   — array of `IBusAttribute` variants
//! * `IBusAttribute` `(sa{sv}uuuu)` — type, value, start character index, end character index
//! * `IBusLookupTable` `(sa{sv}uubbiavav)` — page size, cursor, flags, orientation, candidates,
//!   labels (there is no attachment list: the lookup table has no attributes)
//!
//! All indices are **character** indices, matching what libibus emits; a UTF-8 byte offset would
//! shift the underline on any non-ASCII preedit.

use std::collections::HashMap;

use nayuta_proto::{CandidateItem, CandidateList, PreeditSpan, PreeditStyle};
use zbus::zvariant::{Structure, StructureBuilder, Value};

/// `IBUS_ATTR_TYPE_UNDERLINE`.
pub const ATTR_TYPE_UNDERLINE: u32 = 1;
/// `IBUS_ATTR_TYPE_FOREGROUND`.
pub const ATTR_TYPE_FOREGROUND: u32 = 2;
/// `IBUS_ATTR_TYPE_BACKGROUND`.
pub const ATTR_TYPE_BACKGROUND: u32 = 3;

/// `IBUS_ATTR_UNDERLINE_SINGLE`.
pub const UNDERLINE_SINGLE: u32 = 1;
/// `IBUS_ATTR_UNDERLINE_ERROR` (the wavy red "this may be wrong" underline).
pub const UNDERLINE_ERROR: u32 = 4;

/// `IBUS_ORIENTATION_VERTICAL`.
pub const ORIENTATION_VERTICAL: i32 = 1;
// IBus colours are 24-bit `0x00RRGGBB`; a libibus theme passes them straight to the frontend, so
// an alpha byte would shift every channel (0x0000_00ff is pure blue, not black).
/// Background of the selected segment.
pub const COLOR_SELECTED_BG: u32 = 0x0035_84e4;
/// Foreground of the selected segment.
pub const COLOR_SELECTED_FG: u32 = 0x00ff_ffff;

/// Number of characters (not bytes) in `text`.
pub fn char_len(text: &str) -> u32 {
    text.chars().count() as u32
}

fn attachments() -> Value<'static> {
    // IBus always sends an (usually empty) serialisable attachment dictionary.
    Value::from(HashMap::<String, Value<'static>>::new())
}

fn build(builder: StructureBuilder<'static>) -> Structure<'static> {
    // Every structure below starts with the serialisable name and the attachment dictionary, so
    // it can never be empty.
    builder.build().expect("IBus structures always carry fields")
}

// `Value` serialises as a D-Bus variant (`v`), so `Value::Structure` is exactly the `v` carrying
// `(sa{sv}...)` that IBus expects. Wrapping it in `Value::Value` would add a second variant level
// (`v` holding `v`), which `g_variant_get` in libibus rejects.
fn variant(structure: Structure<'static>) -> Value<'static> {
    Value::Structure(structure)
}

// A structure *field* that is itself a variant needs the explicit wrapper: `StructureBuilder`
// derives each field signature from the field value's own signature, and `Value::Structure`
// reports `(sa{sv}...)` rather than `v`. The explicit wrapper reports `v`; the encoding stays a
// single variant because `(sa{sv}...v...)` declares it as one.
fn variant_field(structure: Structure<'static>) -> Value<'static> {
    Value::Value(Box::new(Value::Structure(structure)))
}

fn serialisable(name: &'static str) -> StructureBuilder<'static> {
    StructureBuilder::new()
        .append_field(Value::from(name))
        .append_field(attachments())
}

/// One styled range of the preedit (`IBusAttribute`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IBusAttribute {
    pub attr_type: u32,
    pub value: u32,
    pub start_index: u32,
    pub end_index: u32,
}

impl IBusAttribute {
    /// GVariant signature of one attribute.
    pub const SIGNATURE: &'static str = "(sa{sv}uuuu)";

    /// An attribute of `attr_type` covering the characters `[start, end)`.
    pub const fn new(attr_type: u32, value: u32, start_index: u32, end_index: u32) -> Self {
        IBusAttribute {
            attr_type,
            value,
            start_index,
            end_index,
        }
    }

    /// The attributes IBus needs to render `style` over `[start, end)`.
    ///
    /// A selected segment gets both a background and a foreground colour: setting only one of them
    /// leaves the text unreadable on themes where the other colour matches the panel.
    pub fn for_style(style: PreeditStyle, start_index: u32, end_index: u32) -> Vec<Self> {
        match style {
            PreeditStyle::Plain => Vec::new(),
            PreeditStyle::Underline => vec![IBusAttribute::new(
                ATTR_TYPE_UNDERLINE,
                UNDERLINE_SINGLE,
                start_index,
                end_index,
            )],
            PreeditStyle::Selected => vec![
                IBusAttribute::new(
                    ATTR_TYPE_BACKGROUND,
                    COLOR_SELECTED_BG,
                    start_index,
                    end_index,
                ),
                IBusAttribute::new(
                    ATTR_TYPE_FOREGROUND,
                    COLOR_SELECTED_FG,
                    start_index,
                    end_index,
                ),
            ],
            PreeditStyle::Ambiguous => vec![IBusAttribute::new(
                ATTR_TYPE_UNDERLINE,
                UNDERLINE_ERROR,
                start_index,
                end_index,
            )],
        }
    }

    /// Structure form of this attribute.
    pub fn to_structure(self) -> Structure<'static> {
        build(
            serialisable("IBusAttribute")
                .append_field(Value::from(self.attr_type))
                .append_field(Value::from(self.value))
                .append_field(Value::from(self.start_index))
                .append_field(Value::from(self.end_index)),
        )
    }

    /// Variant form (`v`) of this attribute.
    pub fn to_value(self) -> Value<'static> {
        variant(self.to_structure())
    }
}

/// A list of preedit attributes (`IBusAttrList`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IBusAttrList {
    pub attributes: Vec<IBusAttribute>,
}

impl IBusAttrList {
    /// GVariant signature of an attribute list.
    pub const SIGNATURE: &'static str = "(sa{sv}av)";

    /// A list holding `attributes`.
    pub fn new(attributes: Vec<IBusAttribute>) -> Self {
        IBusAttrList { attributes }
    }

    /// Attributes describing `spans`, using character indices.
    pub fn for_preedit(spans: &[PreeditSpan]) -> Self {
        let mut attributes = Vec::new();
        let mut index = 0u32;
        for span in spans {
            let length = char_len(&span.text);
            let end = index + length;
            attributes.extend(IBusAttribute::for_style(span.style, index, end));
            index = end;
        }
        IBusAttrList { attributes }
    }

    /// Structure form of this list.
    pub fn to_structure(&self) -> Structure<'static> {
        let attributes: Vec<Value<'static>> = self
            .attributes
            .iter()
            .map(|attribute| attribute.to_value())
            .collect();
        build(serialisable("IBusAttrList").append_field(Value::from(attributes)))
    }

    /// Variant form (`v`) of this list.
    pub fn to_value(&self) -> Value<'static> {
        variant(self.to_structure())
    }
}

/// A UTF-8 text object (`IBusText`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IBusText {
    pub text: String,
    pub attributes: IBusAttrList,
}

impl IBusText {
    /// GVariant signature of a text object.
    pub const SIGNATURE: &'static str = "(sa{sv}sv)";

    /// Plain text without attributes.
    pub fn new(text: impl Into<String>) -> Self {
        IBusText {
            text: text.into(),
            attributes: IBusAttrList::default(),
        }
    }

    /// Text with preedit attributes.
    pub fn with_attributes(text: impl Into<String>, attributes: IBusAttrList) -> Self {
        IBusText {
            text: text.into(),
            attributes,
        }
    }

    /// Preedit text built from daemon spans, with character-indexed attributes.
    pub fn for_preedit(spans: &[PreeditSpan]) -> Self {
        let text: String = spans.iter().map(|span| span.text.as_str()).collect();
        IBusText::with_attributes(text, IBusAttrList::for_preedit(spans))
    }

    /// Structure form of this text object.
    pub fn to_structure(&self) -> Structure<'static> {
        build(
            serialisable("IBusText")
                .append_field(Value::from(self.text.clone()))
                .append_field(variant_field(self.attributes.to_structure())),
        )
    }

    /// Variant form (`v`) of this text object.
    pub fn to_value(&self) -> Value<'static> {
        variant(self.to_structure())
    }
}

/// The candidate window (`IBusLookupTable`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IBusLookupTable {
    pub page_size: u32,
    pub cursor_pos: u32,
    pub cursor_visible: bool,
    pub round: bool,
    pub orientation: i32,
    pub candidates: Vec<IBusText>,
    pub labels: Vec<IBusText>,
}

impl IBusLookupTable {
    /// GVariant signature of a lookup table.
    pub const SIGNATURE: &'static str = "(sa{sv}uubbiavav)";

    /// Lookup table for one page of `list`.
    pub fn from_candidates(list: &CandidateList) -> Self {
        let page_size = list.page_size.clamp(1, 9) as u32;
        let items: Vec<&CandidateItem> = list.items.iter().take(page_size as usize).collect();
        let labels: Vec<IBusText> = (1..=items.len())
            .map(|index| IBusText::new(index.to_string()))
            .collect();
        let candidates: Vec<IBusText> = items
            .iter()
            .map(|item| match &item.annotation {
                Some(annotation) => {
                    IBusText::new(format!("{}  {}", item.surface, annotation))
                }
                None => IBusText::new(item.surface.clone()),
            })
            .collect();
        IBusLookupTable {
            page_size: candidates.len() as u32,
            cursor_pos: list.cursor.min(candidates.len().saturating_sub(1)) as u32,
            cursor_visible: true,
            round: false,
            orientation: ORIENTATION_VERTICAL,
            candidates,
            labels,
        }
    }

    /// Structure form of this lookup table.
    pub fn to_structure(&self) -> Structure<'static> {
        let candidates: Vec<Value<'static>> = self
            .candidates
            .iter()
            .map(IBusText::to_value)
            .collect();
        let labels: Vec<Value<'static>> = self.labels.iter().map(IBusText::to_value).collect();
        build(
            serialisable("IBusLookupTable")
                .append_field(Value::from(self.page_size))
                .append_field(Value::from(self.cursor_pos))
                .append_field(Value::from(self.cursor_visible))
                .append_field(Value::from(self.round))
                .append_field(Value::from(self.orientation))
                .append_field(Value::from(candidates))
                .append_field(Value::from(labels)),
        )
    }

    /// Variant form (`v`) of this lookup table.
    pub fn to_value(&self) -> Value<'static> {
        variant(self.to_structure())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nayuta_proto::{CandidateItem, CandidateList, PreeditSpan, PreeditStyle};
    use zbus::zvariant::{serialized::Context, to_bytes, LE};

    fn round_trip(value: &Value<'static>) -> Value<'static> {
        let ctxt = Context::new_dbus(LE, 0);
        let encoded = to_bytes(ctxt, value).expect("value encodes");
        encoded
            .deserialize::<Value<'_>>()
            .expect("value decodes")
            .0
            .try_to_owned()
            .expect("owned value")
            .into()
    }

    /// Fields of a `v`-wrapped IBus structure.
    ///
    /// `Value` serialises as a variant on its own, so the value must be a structure *directly*; a
    /// `Value::Value` here would mean a variant nested in a variant, which libibus rejects.
    fn fields(value: &Value<'static>) -> Vec<Value<'static>> {
        let Value::Structure(structure) = value else {
            panic!("expected a structure variant, got {value:?}");
        };
        structure
            .fields()
            .iter()
            .map(|field| field.try_to_owned().unwrap().into())
            .collect()
    }

    /// Peels the one variant that wraps `value`, failing on a variant inside a variant.
    fn single_variant(value: Value<'static>) -> Value<'static> {
        let Value::Value(inner) = value else {
            panic!("expected exactly one variant, got {value:?}");
        };
        assert!(
            matches!(*inner, Value::Structure(_)),
            "a variant in a variant would be rejected by libibus: {inner:?}"
        );
        *inner
    }

    /// The `av` elements of a field, each holding exactly one structure.
    ///
    /// A variant carrying a variant (`v` in `v`) is what libibus rejects, so an element may be at
    /// most one `Value::Value` deep.
    fn variants(field: &Value<'static>) -> Vec<Value<'static>> {
        let Value::Array(array) = field else {
            panic!("expected an array, got {field:?}");
        };
        array
            .iter()
            .map(|element| single_variant(element.try_to_owned().unwrap().into()))
            .collect()
    }

    #[test]
    fn signatures_match_libibus() {
        assert_eq!(IBusText::SIGNATURE, "(sa{sv}sv)");
        assert_eq!(IBusAttrList::SIGNATURE, "(sa{sv}av)");
        assert_eq!(IBusAttribute::SIGNATURE, "(sa{sv}uuuu)");
        assert_eq!(IBusLookupTable::SIGNATURE, "(sa{sv}uubbiavav)");
        assert_eq!(IBusText::new("x").to_structure().signature().to_string(), IBusText::SIGNATURE);
        assert_eq!(
            IBusLookupTable::from_candidates(&CandidateList::new(vec!["x".into()], 0))
                .to_structure()
                .signature()
                .to_string(),
            IBusLookupTable::SIGNATURE
        );
    }

    #[test]
    fn every_object_is_wrapped_in_exactly_one_variant() {
        let spans = [PreeditSpan {
            text: "あ".into(),
            style: PreeditStyle::Selected,
        }];
        let values = [
            IBusText::new("x").to_value(),
            IBusAttrList::for_preedit(&spans).to_value(),
            IBusAttribute::new(ATTR_TYPE_UNDERLINE, UNDERLINE_SINGLE, 0, 1).to_value(),
            IBusLookupTable::from_candidates(&CandidateList::new(vec!["x".into()], 0)).to_value(),
        ];
        for value in values {
            assert!(
                matches!(value, Value::Structure(_)),
                "`v` must carry the structure directly, got {value:?}"
            );
            // Encoding it yields a `v` whose contents are `(sa{sv}...)`.
            let declared = value.value_signature().to_string();
            assert!(declared.starts_with('('), "unexpected signature {declared}");
        }
    }

    #[test]
    fn the_encoding_matches_gdbus() {
        // Byte-for-byte the body GDBus produces for a `v` argument holding `IBusText("今日")`, the
        // form libibus parses with `g_variant_get(v, "(&s@a{sv}&s@v)")`. A nested variant would
        // change the two leading bytes and make `ibus-daemon` reject the value.
        const GDBUS_BYTES: &str = concat!(
            "0a2873617b73767d737629000000000008000000494275735465787400000000",
            "000000000000000006000000e4bb8ae697a5000a2873617b73767d6176290000",
            "0c00000049427573417474724c697374000000000000000000000000",
        );
        let value = IBusText::new("今日").to_value();
        let encoded = to_bytes(Context::new_dbus(LE, 0), &(value,)).expect("value encodes");
        let hex: String = encoded
            .bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(hex, GDBUS_BYTES);
    }

    #[test]
    fn text_is_a_serialisable_structure() {
        let text = IBusText::new("今日");
        let text_fields = fields(&text.to_value());
        assert_eq!(text_fields.len(), 4);
        assert_eq!(text_fields[0], Value::from("IBusText"));
        assert!(matches!(text_fields[1], Value::Dict(_)), "attachments are a{{sv}}");
        assert_eq!(text_fields[2], Value::from("今日"));
        // The attributes field is declared `v`, so it decodes as exactly one variant.
        let attributes = single_variant(text_fields[3].clone());
        assert!(matches!(attributes, Value::Structure(_)), "{attributes:?}");

        // The exact bytes survive an encode/decode cycle.
        assert_eq!(round_trip(&text.to_value()), text.to_value());
    }

    #[test]
    fn preedit_attributes_use_character_indices() {
        let spans = vec![
            PreeditSpan {
                text: "きょう".into(),
                style: PreeditStyle::Underline,
            },
            PreeditSpan {
                text: "は".into(),
                style: PreeditStyle::Selected,
            },
            PreeditSpan {
                text: "明日".into(),
                style: PreeditStyle::Ambiguous,
            },
            PreeditSpan {
                text: "".into(),
                style: PreeditStyle::Plain,
            },
        ];
        let attributes = IBusAttrList::for_preedit(&spans);
        // Underline, then the two colours of the selected segment, then the error underline.
        assert_eq!(attributes.attributes.len(), 4);
        // 3 characters but 9 UTF-8 bytes: the end index must be 3.
        assert_eq!(attributes.attributes[0].start_index, 0);
        assert_eq!(attributes.attributes[0].end_index, 3);
        assert_eq!(attributes.attributes[0].attr_type, ATTR_TYPE_UNDERLINE);
        // A selected segment carries 24-bit `0x00RRGGBB` colours for the background and the
        // foreground, so it stays readable on light and dark themes.
        assert_eq!(attributes.attributes[1].start_index, 3);
        assert_eq!(attributes.attributes[1].end_index, 4);
        assert_eq!(attributes.attributes[1].attr_type, ATTR_TYPE_BACKGROUND);
        assert_eq!(attributes.attributes[1].value, COLOR_SELECTED_BG);
        assert_eq!(attributes.attributes[2].attr_type, ATTR_TYPE_FOREGROUND);
        assert_eq!(attributes.attributes[2].value, COLOR_SELECTED_FG);
        assert_eq!(attributes.attributes[2].start_index, 3);
        assert_eq!(attributes.attributes[3].start_index, 4);
        assert_eq!(attributes.attributes[3].end_index, 6);
        assert_eq!(attributes.attributes[3].value, UNDERLINE_ERROR);
        for color in [COLOR_SELECTED_BG, COLOR_SELECTED_FG] {
            assert_eq!(
                color >> 24,
                0,
                "IBus colours have no alpha byte: {color:#010x}"
            );
        }

        // An attribute list is an array of variants and their bounds stay inside the text.
        let text = IBusText::for_preedit(&spans);
        assert_eq!(text.text, "きょうは明日");
        let total = char_len(&text.text);
        for attribute in &attributes.attributes {
            assert!(attribute.end_index <= total, "{attribute:?} exceeds {total}");
            assert!(attribute.start_index <= attribute.end_index);
        }
        let text_fields = fields(&text.to_value());
        let Value::Structure(list) = &single_variant(text_fields[3].clone()) else {
            panic!("attributes are a single variant");
        };
        let list_fields: Vec<Value<'_>> = list
            .fields()
            .iter()
            .map(|field| field.try_to_owned().unwrap().into())
            .collect();
        let array = variants(&list_fields[2]);
        assert_eq!(array.len(), 4);
        for element in &array {
            assert!(matches!(element, Value::Structure(_)), "{element:?}");
        }
        assert_eq!(round_trip(&text.to_value()), text.to_value());
    }

    #[test]
    fn lookup_table_matches_the_candidate_page() {
        let list = CandidateList {
            items: vec![
                CandidateItem {
                    surface: "今日".into(),
                    annotation: Some("きょう".into()),
                },
                CandidateItem {
                    surface: "京".into(),
                    annotation: None,
                },
            ],
            cursor: 1,
            page_size: 9,
        };
        let table = IBusLookupTable::from_candidates(&list);
        assert_eq!(table.page_size, 2);
        assert_eq!(table.cursor_pos, 1);
        assert!(table.cursor_visible);
        assert_eq!(table.orientation, ORIENTATION_VERTICAL);
        assert_eq!(table.labels.len(), 2);
        assert_eq!(table.labels[0].text, "1");
        assert_eq!(table.labels[1].text, "2");
        assert_eq!(table.candidates[0].text, "今日  きょう");
        assert_eq!(table.candidates[1].text, "京");

        let table_fields = fields(&table.to_value());
        // `(sa{sv}uubbiavav)`: no attachment list of its own, so nine fields and not ten.
        assert_eq!(table_fields.len(), 9);
        assert_eq!(table_fields[0], Value::from("IBusLookupTable"));
        assert!(matches!(table_fields[1], Value::Dict(_)), "attachments are a{{sv}}");
        assert_eq!(table_fields[2], Value::from(2u32));
        assert_eq!(table_fields[3], Value::from(1u32));
        assert_eq!(table_fields[4], Value::from(true));
        assert_eq!(table_fields[5], Value::from(false));
        assert_eq!(table_fields[6], Value::from(ORIENTATION_VERTICAL));
        let candidates = variants(&table_fields[7]);
        let labels = variants(&table_fields[8]);
        assert_eq!(candidates.len(), 2);
        assert_eq!(labels.len(), 2);
        assert_eq!(fields(&candidates[0])[2], Value::from("今日  きょう"));
        assert_eq!(fields(&labels[1])[2], Value::from("2"));
        assert_eq!(round_trip(&table.to_value()), table.to_value());
    }

    #[test]
    fn labels_and_page_size_never_exceed_nine() {
        let items: Vec<CandidateItem> = (0..20)
            .map(|index| CandidateItem {
                surface: format!("c{index}"),
                annotation: None,
            })
            .collect();
        let table = IBusLookupTable::from_candidates(&CandidateList {
            items,
            cursor: 0,
            page_size: 9,
        });
        assert_eq!(table.candidates.len(), 9);
        assert_eq!(table.labels.len(), 9);
        assert_eq!(table.page_size, 9);
    }
}
